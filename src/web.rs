//! HTTP server: JSON API under `/api` and the embedded single-page web UI.

use crate::filament_types::{FilamentType, FilamentTypeInput};
use crate::shop_colors::ShopColorInput;
use crate::calc::{self, CalcRequest, Settings};
use crate::customer_mails::When;
use crate::db::{Assignment, Db, Job, ManualJob, Material, MeterConfig, Spool, SpoolInput};
use crate::auth::{self, Caller, Login};
use crate::guard;
use crate::many::Of;
use crate::preview::render_async;
use crate::tracker::Live;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Multipart, Path, Query, Request, State};
use axum::http::{header, request::Parts, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, LazyLock};
use tokio::sync::Semaphore;

pub(crate) const INDEX_HTML: &str = include_str!("../static/index.html");
pub(crate) const LOGIN_HTML: &str = include_str!("../static/login.html");
const FONT: &[u8] = include_bytes!("../static/inter.woff2");
// For the app on the home screen of a phone
const MANIFEST: &str = include_str!("../static/app/manifest.webmanifest");
const SERVICE_WORKER: &str = include_str!("../static/app/sw.js");
const OFFLINE_HTML: &str = include_str!("../static/app/offline.html");
const ICON_180: &[u8] = include_bytes!("../static/app/icon-180.png");
const ICON_192: &[u8] = include_bytes!("../static/app/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../static/app/icon-512.png");
const ICON_MASKABLE: &[u8] = include_bytes!("../static/app/icon-maskable-512.png");
const HANDBOOK: &str = include_str!("../docs/handbook.md");
/// Largest upload (3D files), the page checks it before it sends anything (`UPLOAD_MB`).
const UPLOAD_LIMIT: usize = 256 * 1024 * 1024;
/// Largest file the shop can have drawn.
const SHOP_PREVIEW_LIMIT: usize = 64 * 1024 * 1024;
/// All files of a shop request together.
const REQUEST_LIMIT: usize = 128 * 1024 * 1024;
/// Largest backup ZIP that can be uploaded for a restore.
const RESTORE_LIMIT: usize = 2048 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Db>,
    pub live: Live,
    /// Tells the MQTT tracker to (re)subscribe power meter topics.
    pub meters_changed: Arc<tokio::sync::Notify>,
    /// Reverse proxies outside the own network, see `guard::client_ip`.
    pub proxies: Arc<Vec<IpAddr>>,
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
        .route("/auth/state", get(auth_state))
        .route("/auth/login", post(auth_login))
        .route("/auth/setup", post(auth_setup))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/me", get(auth_me))
        .route("/auth/confirm", get(auth_confirmed).post(auth_confirm))
        .route("/auth/2fa", get(new_two_factor).post(enable_two_factor).delete(disable_two_factor))
        .route("/auth/2fa/codes", post(new_recovery_codes))
        .route("/auth/devices", get(list_devices))
        .route("/auth/devices/{id}", axum::routing::delete(end_device))
        .route("/users", get(list_users).post(create_user))
        .route("/users/{id}/password", put(set_user_password))
        .route("/users/{id}", axum::routing::delete(delete_user))
        .route("/tokens", get(list_tokens).post(create_token))
        .route("/tokens/{id}", axum::routing::delete(revoke_token))
        .route("/health", get(health))
        .route("/status", get(system_status))
        .route("/overview", get(overview))
        .route("/finance", get(get_finance))
        .route("/finance-settings", put(put_finance_settings))
        .route("/expenses", post(create_expense))
        .route("/expenses/{id}", put(update_expense).delete(delete_expense))
        .route("/spools", get(list_spools).post(create_spools))
        .route("/spools/{id}", put(update_spool).delete(delete_spool))
        .route("/spools/{id}/remaining", post(set_remaining))
        .route("/spools/{id}/full-weight", post(set_full_weight))
        .route("/assign", post(assign))
        .route("/filament-types", get(list_filament_types).post(create_filament_type))
        .route("/filament-types/{id}", put(update_filament_type).delete(delete_filament_type))
        .route("/shop-colors", get(list_shop_colors).post(create_shop_color))
        .route("/shop-colors/{id}", put(update_shop_color).delete(delete_shop_color))
        .route("/packaging", get(list_packaging).post(create_packaging))
        .route("/packaging/{id}", put(update_packaging).delete(delete_packaging))
        .route("/packaging/{id}/restock", post(restock_packaging))
        .route("/dryers", get(list_dryers).post(create_dryer))
        .route("/dryers/{id}", put(update_dryer).delete(delete_dryer))
        .route("/dryers/{id}/start", post(start_dryer))
        .route("/dryers/{id}/stop", post(stop_dryer))
        .route("/dryer-order", put(order_dryers))
        .route("/dryer-runs", get(list_dryer_runs))
        .route("/dryer-runs/{id}", put(update_dryer_run).delete(delete_dryer_run))
        .route("/jobs", get(list_jobs))
        .route("/jobs/manual", post(create_manual_job))
        .route("/jobs/archive", put(archive_jobs))
        .route("/jobs/private", put(private_jobs))
        .route("/jobs/{id}", put(update_job).delete(delete_job))
        .route("/usages/{id}", put(reassign_usage))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/filament-colors", get(|| async { Json(crate::colors::list()) }))
        .route("/materials", get(list_materials).put(put_material))
        .route("/materials/{name}", axum::routing::delete(delete_material))
        .route("/printers/{name}", put(update_printer).delete(delete_printer))
        .route("/printer-order", put(order_printers))
        .route("/calculate", post(calculate))
        .route("/power-stats", get(power_stats))
        .route("/todo", get(get_todo))
        .route("/automation", get(get_automation).put(put_automation))
        .route("/orders", get(list_orders).post(create_order))
        .route("/orders/{id}", get(get_order).put(update_order).delete(delete_order))
        .route("/orders/{id}/steps", post(tick_step))
        .route("/orders/{id}/reopen", post(reopen_order))
        .route("/orders/{id}/slice", post(slice_order))
        .route("/slice/read", post(read_slices).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/slice/calc", post(calc_print))
        .route("/orders/{id}/items", post(add_item))
        .route("/orders/print-price", post(print_price))
        .route("/orders/{id}/prints", post(add_prints))
        .route("/orders/{id}/products", post(add_product_item))
        .route("/orders/{id}/invoice", post(create_invoice))
        .route("/orders/{id}/direct-sale", post(sell_direct))
        .route("/orders/{id}/parcel", put(put_parcel))
        .route("/orders/{id}/packaging", put(put_order_packaging))
        .route("/orders/{id}/customer-mail", put(put_customer_mail))
        .route("/orders/{id}/copy", post(copy_order))
        .route("/orders/{id}/quote", get(quote_pdf))
        .route("/orders/{id}/delivery-note", get(delivery_note_pdf))
        .route("/orders/{id}/papers", get(order_papers))
        .route("/orders/{id}/letter", get(get_letter).put(put_letter).post(write_letter))
        .route("/orders/{id}/discount", put(put_order_discount))
        .route("/discount-codes", get(list_discount_codes).post(create_discount_code))
        .route("/discount-codes/{id}", put(update_discount_code).delete(delete_discount_code))
        .route("/discount-codes/ebay-sync", post(sync_discount_codes))
        .route("/items/{id}", put(update_item).delete(delete_item))
        .route("/items/{id}/move", post(move_item))
        .route("/items/{id}/calc", get(get_item_calc).put(put_item_calc))
        .route("/customers", get(list_customers))
        .route("/products", get(list_products).post(create_product))
        .route("/products/{id}", put(update_product).delete(delete_product))
        .route("/products/{id}/stock", post(adjust_stock))
        .route("/products/{id}/favorite", put(put_product_favorite))
        .route("/products/{id}/packaging", put(put_product_packaging))
        .route("/products/{id}/variants", put(put_product_variants))
        .route("/shipping-methods", get(list_shipping).post(create_shipping))
        .route("/shipping-methods/services", get(shipping_services))
        .route("/parcel", post(article_parcel))
        .route("/shipping-methods/ebay-check", get(shipping_ebay_check).post(shipping_ebay_apply))
        .route("/shipping-methods/{id}", put(update_shipping).delete(delete_shipping))
        .route("/shipping-order", put(order_shipping))
        .route("/orders/{id}/shipping", post(add_order_shipping))
        .route("/inventory", get(inventory))
        .route("/products/{id}/ebay", put(put_product_ebay).post(sync_product_ebay))
        .route("/products/{id}/ebay/activate", post(activate_product_ebay))
        .route("/text-images", post(upload_text_image).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/text-images/{id}", get(get_text_image))
        .route("/description/preview", post(preview_description))
        .route("/products/{id}/images/order", put(order_product_images))
        .route("/products/{id}/images", post(upload_product_images).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/product-images/{id}", get(get_product_image).delete(delete_product_image))
        .route(
            "/products/{id}/model",
            get(get_product_model)
                .post(upload_product_model)
                .put(put_product_model)
                .delete(delete_product_model)
                .layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/products/{id}/model/preview", get(get_product_model_preview))
        .route("/products/{id}/model/cutout", get(product_model_cutout))
        .route("/models/{id}/cutout", get(model_cutout))
        .route("/products/{id}/model/measure", get(measure_product_model))
        .route("/models/{id}/measure", get(measure_model))
        .route("/model-measure", post(measure_file).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/model-estimate", get(estimate_choices).post(estimate_model))
        .route("/pictures/model", post(file_cutout).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/pictures/mask", post(picture_mask))
        .route("/pictures/background", post(start_background))
        .route("/pictures/realistic", post(start_realistic).layer(DefaultBodyLimit::max(8 << 20)))
        .route("/pictures/background/{id}", get(get_background))
        .route("/products/{id}/model/library", post(product_model_from_library).put(product_model_to_library))
        .route("/models", get(list_models).post(upload_models).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/models/{id}", put(update_model).delete(delete_model))
        .route("/models/{id}/file", get(get_model_file).put(replace_model_file).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/models/{id}/preview", get(get_model_preview))
        .route("/models/{id}/order", post(model_to_order))
        .route("/jobs/{id}/model", put(put_job_model))
        .route("/jobs/{id}/order", put(put_job_order))
        .route("/jobs/{id}/part", put(put_job_part))
        .route("/jobs/{id}/stock", put(put_job_stock))
        .route("/jobs/{id}/split", get(get_job_split).post(split_job))
        .route("/files/{id}/library", post(file_to_library))
        .route("/products/ebay/refresh", post(refresh_product_ebay))
        .route("/shop/ping", get(shop_ping))
        .route("/shop/listings", get(shop_listings))
        .route("/shop/etsy", get(shop_etsy))
        .route("/shop/etsy/images/{product_id}/{key}", get(shop_etsy_image))
        .route("/shop/articles", get(shop_articles))
        .route("/shop/articles/images/{product_id}/{key}", get(shop_article_image))
        .route("/shop/article-requests", post(shop_article_request).layer(DefaultBodyLimit::max(64 * 1024)))
        .route("/shop/options", get(shop_options))
        .route("/shop/estimate", post(shop_estimate))
        .route("/shop/discount", post(shop_discount))
        .route("/shop/ebay-deletion", get(ebay_deletion_check).post(ebay_deletion_notice).layer(DefaultBodyLimit::max(64 * 1024)))
        .route("/shop/requests", post(shop_request).layer(DefaultBodyLimit::max(REQUEST_LIMIT)))
        .route("/shop/requests/{number}", get(shop_request_status))
        .route("/shop/preview", post(shop_preview).layer(DefaultBodyLimit::max(SHOP_PREVIEW_LIMIT)))
        .route("/shop-settings", get(get_shop_settings).put(put_shop_settings))
        .route("/throughput", get(get_throughput))
        .route("/mail-settings", get(get_mail_settings).put(put_mail_settings))
        .route("/mail-test", post(mail_test))
        .route("/inbox", get(get_inbox))
        .route("/inbox/fetch", post(fetch_inbox))
        .route("/inbox/{id}", put(update_inbox_mail).delete(delete_inbox_mail))
        .route("/inbox/{id}/order", put(put_inbox_order))
        .route("/inbox/{id}/answer", get(get_inbox_answer).post(post_inbox_answer))
        .route("/inbox-files/{id}", get(download_inbox_file))
        .route("/inbox-files/{id}/order", post(inbox_file_to_order))
        .route("/reminder", post(send_reminder))
        .route("/ebay-settings", get(get_ebay_settings).put(put_ebay_settings))
        .route("/ai-settings", get(get_ai_settings).put(put_ai_settings))
        .route("/ai/generate", post(ai_generate).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/ebay/categories", get(ebay_categories))
        .route("/ebay/specifics", post(ebay_specifics))
        .route("/ebay/consent", get(ebay_consent))
        .route("/ebay/connect", post(ebay_connect))
        .route("/ebay/disconnect", post(ebay_disconnect))
        .route("/ebay/policies", get(ebay_policies))
        .route("/ebay/policies/{kind}/{id}", put(change_ebay_policy))
        .route("/ebay/sandbox-policies", post(ebay_sandbox_policies))
        .route("/orders/{id}/ebay", get(get_order_ebay).post(create_order_ebay))
        .route("/orders/{id}/ebay/end", post(end_order_ebay))
        .route("/orders/{id}/ebay/ship", post(ship_order_ebay))
        .route("/ebay/orders/sync", post(sync_ebay_orders))
        .route("/etsy-settings", get(get_etsy_settings).put(put_etsy_settings))
        .route("/fees", get(get_fees))
        .route("/etsy/consent", get(etsy_consent))
        .route("/etsy/connect", post(etsy_connect))
        .route("/etsy/disconnect", post(etsy_disconnect))
        .route("/etsy/shop-data", get(etsy_shop_data))
        .route("/etsy/taxonomy", get(etsy_taxonomy))
        .route("/etsy/orders/sync", post(sync_etsy_orders))
        .route("/products/{id}/etsy", put(put_product_etsy).post(sync_product_etsy))
        .route("/orders/{id}/etsy/ship", post(ship_order_etsy))
        .route("/orders/{id}/files", post(upload_file).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/files/{id}", get(download_file).delete(delete_file))
        .route("/files/{id}/preview", get(file_preview))
        .route("/orders/{id}/mail-quote", post(mail_quote))
        .route("/orders/{id}/send-quote", post(send_quote))
        .route("/article-requests", get(get_article_requests))
        .route("/article-requests/{id}/confirm", post(confirm_article_request))
        .route("/article-requests/{id}/message", get(get_article_message).post(post_article_message))
        .route("/orders/{id}/message", get(get_order_message).post(post_order_message))
        .route("/invoices/{id}/mail", get(get_invoice_mail).post(mail_invoice))
        .route("/handbook", get(|| async { ([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], HANDBOOK) }))
        .route("/invoices", get(list_invoices))
        .route("/invoices/export.csv", get(export_invoices))
        .route("/invoices/{id}", put(update_invoice))
        .route("/invoices/{id}/pdf", get(invoice_pdf))
        .route("/company", get(get_company).put(put_company))
        .route("/backup-settings", get(get_backup_settings).put(put_backup_settings))
        .route("/backup-webdav-test", post(backup_webdav_test))
        .route("/backups", post(create_backup))
        .route("/backups/restore", post(restore_backup_upload).layer(DefaultBodyLimit::max(RESTORE_LIMIT)))
        .route("/backups/{name}", get(download_backup).delete(delete_backup))
        .route("/backups/{name}/restore", post(restore_backup_file))
        .route("/reset", get(get_reset).post(post_reset))
        .route("/orders/{id}/ship-labels", post(upload_ship_label).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)))
        .route("/ship-labels/{id}", get(download_ship_label).delete(delete_ship_label))
        .route("/ship-labels/{id}/plan", get(ship_label_plan))
        .route("/ship-labels/{id}/preview/{page}", get(ship_label_preview))
        .route("/ship-labels/{id}/pdf", get(ship_label_pdf))
        .route("/labels", get(get_labels).put(put_labels))
        .route("/labels/ship-used", put(put_ship_used))
        .route("/labels/product", put(put_product_labels))
        .route("/labels/product/rows", get(product_label_rows))
        .route("/labels/product/preview", post(product_label_preview))
        .route("/labels/product/pdf", get(product_label_pdf))
        .route("/labels/preview", post(label_preview))
        .route("/labels/pdf", get(label_pdf))
        .route("/company/logo", get(get_logo).put(put_logo).delete(delete_logo));

    let icon = |png: &'static [u8]| get(move || async move { ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=86400")], png) });

    Router::new()
        .route("/", get(index))
        .route("/offline", get(|| async { Html(OFFLINE_HTML) }))
        .route("/manifest.webmanifest", get(|| async { ([(header::CONTENT_TYPE, "application/manifest+json"), (header::CACHE_CONTROL, "no-cache")], MANIFEST) }))
        .route("/sw.js", get(service_worker))
        .route("/assets/icon-180.png", icon(ICON_180))
        .route("/assets/icon-192.png", icon(ICON_192))
        .route("/assets/icon-512.png", icon(ICON_512))
        .route("/assets/icon-maskable-512.png", icon(ICON_MASKABLE))
        .route("/login", get(|| async { Html(LOGIN_HTML) }))
        .route("/assets/inter.woff2", get(|| async { ([(header::CONTENT_TYPE, "font/woff2"), (header::CACHE_CONTROL, "public, max-age=2592000")], FONT) }))
        .route("/etsy/callback", get(etsy_callback))
        .nest("/api", api)
        .layer(middleware::from_fn(crate::tasks::detach))
        .layer(middleware::from_fn_with_state(state.clone(), require_login))
        .layer(middleware::from_fn(guard::headers))
        .layer(middleware::from_fn(crate::gzip::answers))
        .with_state(state)
}

async fn index(headers: HeaderMap) -> Response {
    static PAGE: LazyLock<crate::gzip::Page> = LazyLock::new(|| crate::gzip::Page::new(INDEX_HTML));
    PAGE.answer(&headers)
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|h| h.to_str().ok()).flat_map(|h| h.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ").map(|t| t.trim().to_string())
}

/// Address of the visitor, for the handlers.
#[derive(Clone, Copy)]
struct Client(IpAddr);

/// `Db::check_login`. One login at a time and off the async threads: Argon2 is slow on
/// purpose, and a flood of logins must not slow down everything else.
async fn check_login(db: &Arc<Db>, client: IpAddr, username: &str, password: &str, code: &str) -> Result<Login, ApiError> {
    static ONE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));
    let locked = || ApiError(StatusCode::TOO_MANY_REQUESTS, "Zu viele Fehlversuche. Versuche es in 15 Minuten wieder.".into());
    let failed = |e: String| {
        tracing::error!("Login: {e}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Die Anmeldung ist gerade nicht möglich".into())
    };
    if auth::locked(client, username) {
        return Err(locked());
    }
    let permit = ONE.clone().acquire_owned().await.map_err(|e| failed(e.to_string()))?;
    let (db, username, password, code) = (db.clone(), username.to_string(), password.to_string(), code.to_string());
    let login = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        db.check_login(client, &username, &password, &code)
    });
    match login.await.map_err(|e| failed(e.to_string()))?.map_err(failed)? {
        Login::Locked => Err(locked()),
        login => Ok(login),
    }
}

/// Why a login did not work, and whether the code is what is missing.
fn login_error(login: &Login, client: IpAddr) -> (&'static str, bool) {
    match login {
        Login::NeedsCode => ("Gib den Code aus deiner Authenticator-App ein", true),
        Login::WrongCode => ("Der Code stimmt nicht. Jeder Code gilt nur kurz und nur einmal.", true),
        Login::CodesLocked => ("Zu viele falsche Codes. Es geht nur noch mit einem Ersatzcode.", true),
        _ if guard::private(client) => ("Benutzername oder Passwort falsch", false),
        // also for a correct password without two-factor authentication
        _ => ("Benutzername oder Passwort falsch. Von außerhalb deines Netzes geht die Anmeldung nur mit eingerichteter Zwei-Faktor-Anmeldung.", false),
    }
}

/// Who is calling: session cookie, Bearer token or basic auth with a Layra user.
async fn caller(db: &Arc<Db>, headers: &HeaderMap, client: IpAddr) -> Result<Option<Caller>, ApiError> {
    if let Some((id, confirmed)) = cookie(headers, auth::COOKIE).and_then(|t| db.session_user(&t)) {
        return Ok(Some(Caller::User { id, confirmed }));
    }
    if let Some(t) = bearer(headers) {
        return Ok(db.check_api_token(&t).map(|(id, scope)| Caller::Token { id, scope }));
    }
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Basic "))
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b.trim()).ok())
        .and_then(|b| String::from_utf8(b).ok());
    if let Some((user, pass)) = basic.as_deref().and_then(|c| c.split_once(':')) {
        return match check_login(db, client, user, pass, "").await? {
            Login::Ok(id, _) => Ok(Some(Caller::User { id, confirmed: true })),
            Login::Wrong => Ok(None),
            _ => Err(ApiError(StatusCode::UNAUTHORIZED, "Mit Zwei-Faktor-Anmeldung brauchen Programme einen API-Token".into())),
        };
    }
    Ok(None)
}

/// The user logged in. Programs with a token are refused: whoever gets hold of a token must not
/// be able to make further logins with it.
struct Person(i64);

impl<S: Send + Sync> FromRequestParts<S> for Person {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        match parts.extensions.get::<Caller>() {
            Some(Caller::User { id, .. }) => Ok(Person(*id)),
            _ => Err(ApiError(StatusCode::FORBIDDEN, "Das geht nur mit einer Anmeldung, nicht mit einem API-Token".into())),
        }
    }
}

/// For what gives lasting access, or takes or deletes everything at once: an open browser is not
/// enough, the password must have been entered in the last minutes.
struct Confirmed;

impl<S: Send + Sync> FromRequestParts<S> for Confirmed {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        parts.extensions.get::<Caller>().map_or(Err(confirm_first()), confirmed).map(|_| Confirmed)
    }
}

fn confirmed(who: &Caller) -> Result<(), ApiError> {
    match who {
        Caller::User { confirmed: false, .. } => Err(confirm_first()),
        _ => Ok(()),
    }
}

/// On this status the web interface asks for the password (`auth_confirm`) and tries again.
fn confirm_first() -> ApiError {
    ApiError(StatusCode::PRECONDITION_REQUIRED, "Bitte erst mit deinem Passwort bestätigen".into())
}

/// Named after the version, so that every update brings a fresh offline page.
async fn service_worker() -> Response {
    let script = SERVICE_WORKER.replace("{version}", env!("CARGO_PKG_VERSION"));
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], script).into_response()
}

const PUBLIC: &[&str] = &[
    "/login",
    "/offline",
    "/manifest.webmanifest",
    "/sw.js",
    "/assets/inter.woff2",
    "/assets/icon-180.png",
    "/assets/icon-192.png",
    "/assets/icon-512.png",
    "/assets/icon-maskable-512.png",
    "/api/auth/state",
    "/api/auth/login",
    "/api/auth/setup",
    "/api/health",
];

async fn require_login(State(st): State<AppState>, headers: HeaderMap, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let client = guard::client(&req, &st.proxies);
    req.extensions_mut().insert(Client(client));
    let public = PUBLIC.contains(&path.as_str());
    let who = if public {
        None
    } else {
        match caller(&st.db, &headers, client).await {
            Ok(w) => w,
            Err(e) => return e.into_response(),
        }
    };
    // tokens are sent by programs; everything else may be a browser that another website controls
    let writes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if writes && !matches!(who, Some(Caller::Token { .. })) && !guard::same_origin(&headers) {
        return ApiError(StatusCode::FORBIDDEN, "Diese Anfrage kam von einer anderen Webseite".into()).into_response();
    }
    if public {
        return next.run(req).await;
    }
    let allowed = match &who {
        Some(Caller::User { .. }) => true,
        Some(Caller::Token { scope, .. }) => scope == "admin" || (scope == "shop" && path.starts_with("/api/shop/")),
        None => false,
    };
    if allowed {
        req.extensions_mut().insert(who.clone().expect("allowed caller"));
        return next.run(req).await;
    }
    if path.starts_with("/api/shop/") {
        return ApiError(StatusCode::UNAUTHORIZED, "Ungültiger oder fehlender Shop-Token".into()).into_response();
    }
    if path.starts_with("/api/") {
        let msg = if who.is_some() { "Dieser Token darf das nicht" } else { "Bitte anmelden" };
        return ApiError(if who.is_some() { StatusCode::FORBIDDEN } else { StatusCode::UNAUTHORIZED }, msg.into()).into_response();
    }
    axum::response::Redirect::to("/login").into_response()
}

// ---------- status ----------

/// Public: is Layra running (for monitoring and the shop). Strangers need not know the version.
async fn health(axum::Extension(Client(client)): axum::Extension<Client>) -> Json<Value> {
    let version = guard::private(client).then_some(env!("CARGO_PKG_VERSION"));
    Json(json!({ "status": "ok", "app": "layra", "version": version }))
}

/// For the shop (shop token): Layra is reachable and the token is valid.
async fn shop_ping() -> Json<Value> {
    Json(json!({ "status": "ok", "app": "layra", "version": env!("CARGO_PKG_VERSION") }))
}

/// For the shop (shop token): eBay listings Layra keeps online (articles, not the custom
/// "Reserviert für" offers; their numbers come separately in `custom` so the shop can hide them). The shop loads them by item number, so they show up even when
/// eBay's search does not find them (always the case in the sandbox).
async fn shop_listings(State(st): State<AppState>) -> ApiResult<Value> {
    let favorites: Vec<i64> = st.db.products()?.into_iter().filter(|p| p.favorite).map(|p| p.id).collect();
    let items: Vec<Value> = st
        .db
        .ebay_products()?
        .into_iter()
        .filter(|e| e.status == "aktiv" && !e.listing_id.is_empty() && (e.quantity > 0 || e.on_demand > 0))
        .map(|e| json!({ "listing_id": e.listing_id, "product_id": e.product_id, "url": e.url, "favorite": favorites.contains(&e.product_id), "attrs": st.db.variant_attrs(e.product_id), "values": st.db.variant_choices(e.product_id), "variants": st.db.variant_pictures(e.product_id).unwrap_or_default() }))
        .collect();
    // Custom offers for single customers: the shop must never show them, even when eBay's search finds them.
    let custom = st.db.ebay_custom_listing_ids()?;
    Ok(Json(json!({ "sandbox": st.db.ebay_settings().sandbox, "items": items, "custom": custom })))
}

/// For the shop (shop token): the articles Layra keeps online on Etsy, with texts, prices,
/// variants and picture keys. The shop shows them and links to Etsy for buying.
async fn shop_etsy(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::etsy_products::shop_catalog(&st.db)?))
}

/// For the shop (shop token): a picture of an article online on Etsy.
async fn shop_etsy_image(State(st): State<AppState>, Path((product_id, key)): Path<(i64, String)>) -> Result<Response, ApiError> {
    let (data, ct) = crate::etsy_products::shop_image(&st.db, product_id, &key)
        .await?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Bild nicht gefunden".into()))?;
    Ok(([(header::CONTENT_TYPE, ct)], data).into_response())
}

/// For the shop (shop token): the articles that are only offered on request.
async fn shop_articles(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::shop_articles::catalog(&st.db)?))
}

/// For the shop (shop token): a picture of an article on request.
async fn shop_article_image(State(st): State<AppState>, Path((product_id, key)): Path<(i64, String)>) -> Result<Response, ApiError> {
    let (data, ct) = crate::shop_articles::image(&st.db, product_id, &key)
        .await?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Bild nicht gefunden".into()))?;
    Ok(([(header::CONTENT_TYPE, ct)], data).into_response())
}

/// Status of MQTT broker, shop and eBay connection for the header of the web UI.
async fn system_status(State(st): State<AppState>, Query(q): Query<BTreeMap<String, String>>) -> ApiResult<Value> {
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "started": crate::status::started_at(),
        "database": if st.db.is_postgres() { "PostgreSQL" } else { "SQLite" },
        "systems": crate::status::all(&st.db, q.get("fresh").is_some_and(|v| v == "1" || v == "true")).await,
    })))
}

// ---------- login, users, tokens ----------

fn session_cookie(headers: &HeaderMap, value: &str, max_age: i64) -> String {
    let secure = if guard::https(headers) { "; Secure" } else { "" };
    format!("{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}", auth::COOKIE)
}

async fn auth_state(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "setup": !st.db.has_users() })))
}

#[derive(Deserialize)]
struct LoginInput {
    username: String,
    password: String,
    /// From the authenticator app, or a recovery code.
    #[serde(default)]
    code: String,
}

fn login_response(st: &AppState, headers: &HeaderMap, client: IpAddr, uid: i64, notice: &str) -> Result<Response, ApiError> {
    let agent = headers.get(header::USER_AGENT).and_then(|h| h.to_str().ok()).unwrap_or("");
    let token = st.db.create_session(uid, agent, client)?;
    let cookie = session_cookie(headers, &token, auth::SESSION_DAYS * 86400);
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true, "notice": notice }))).into_response())
}

async fn auth_login(
    State(st): State<AppState>,
    axum::Extension(Client(client)): axum::Extension<Client>,
    headers: HeaderMap,
    Json(l): Json<LoginInput>,
) -> Result<Response, ApiError> {
    match check_login(&st.db, client, &l.username, &l.password, &l.code).await? {
        Login::Ok(uid, notice) => {
            tracing::info!("Login: {} von {client}", l.username.trim());
            login_response(&st, &headers, client, uid, &notice)
        }
        failed => {
            let (error, code) = login_error(&failed, client);
            Ok((StatusCode::UNAUTHORIZED, Json(json!({ "error": error, "code": code }))).into_response())
        }
    }
}

/// The first account, only while there is none and only from the own network.
async fn auth_setup(
    State(st): State<AppState>,
    axum::Extension(Client(client)): axum::Extension<Client>,
    headers: HeaderMap,
    Json(l): Json<LoginInput>,
) -> Result<Response, ApiError> {
    let refuse = |why: &str| ApiError(StatusCode::FORBIDDEN, why.into());
    let exists = || refuse("Es gibt schon ein Konto. Bitte anmelden.");
    if st.db.has_users() {
        return Err(exists());
    }
    if !guard::private(client) {
        return Err(refuse("Das erste Konto lässt sich nur aus deinem eigenen Netz anlegen, oder auf dem Server mit layra --set-password NAME."));
    }
    let uid = st.db.create_first_user(&l.username, &l.password)?.ok_or_else(exists)?;
    login_response(&st, &headers, client, uid, "")
}

async fn auth_logout(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(t) = cookie(&headers, auth::COOKIE) {
        st.db.delete_session(&t);
    }
    ([(header::SET_COOKIE, session_cookie(&headers, "", 0))], Json(json!({ "ok": true }))).into_response()
}

async fn auth_me(State(st): State<AppState>, axum::Extension(who): axum::Extension<Caller>) -> ApiResult<Value> {
    Ok(Json(match who {
        Caller::User { id, .. } => json!({ "user": st.db.user(id), "token": null }),
        Caller::Token { id, scope } => json!({ "user": null, "token": { "id": id, "scope": scope } }),
    }))
}

#[derive(Deserialize)]
struct ConfirmInput {
    password: String,
    #[serde(default)]
    code: String,
}

/// The password again, for `Confirmed`. With two-factor authentication also a code.
async fn auth_confirm(
    State(st): State<AppState>,
    axum::Extension(Client(client)): axum::Extension<Client>,
    Person(uid): Person,
    headers: HeaderMap,
    Json(c): Json<ConfirmInput>,
) -> ApiResult<Value> {
    let user = st.db.user(uid).ok_or("Benutzer nicht gefunden".to_string())?;
    match check_login(&st.db, client, &user.username, &c.password, &c.code).await? {
        Login::Ok(..) => {
            st.db.confirm_session(&cookie(&headers, auth::COOKIE).unwrap_or_default())?;
            Ok(Json(json!({ "ok": true })))
        }
        // 401 would mean that the session has ended
        failed => Err(ApiError(StatusCode::FORBIDDEN, login_error(&failed, client).0.replace("Benutzername oder ", ""))),
    }
}

/// For the web interface to ask before a download or an upload.
async fn auth_confirmed(_: Confirmed) -> ApiResult<Value> {
    Ok(Json(json!({ "ok": true })))
}

/// A new secret for the authenticator app.
async fn new_two_factor(State(st): State<AppState>, Person(uid): Person) -> ApiResult<crate::two_factor::Setup> {
    let user = st.db.user(uid).ok_or("Benutzer nicht gefunden".to_string())?;
    Ok(Json(crate::two_factor::setup(&user.username)?))
}

#[derive(Deserialize)]
struct TwoFactorInput {
    secret: String,
    code: String,
}

/// Switches it on, or moves it to another phone.
async fn enable_two_factor(State(st): State<AppState>, Person(uid): Person, _: Confirmed, headers: HeaderMap, Json(t): Json<TwoFactorInput>) -> ApiResult<Value> {
    let codes = st.db.enable_two_factor(uid, &t.secret, &t.code)?;
    // the other logins were made without it
    st.db.delete_sessions(uid, cookie(&headers, auth::COOKIE).as_deref());
    Ok(Json(json!({ "codes": codes })))
}

async fn disable_two_factor(State(st): State<AppState>, Person(uid): Person, _: Confirmed) -> ApiResult<Value> {
    st.db.disable_two_factor(uid)?;
    Ok(Json(json!({ "ok": true })))
}

async fn new_recovery_codes(State(st): State<AppState>, Person(uid): Person, _: Confirmed) -> ApiResult<Value> {
    if !st.db.user(uid).is_some_and(|u| u.two_factor) {
        return Err(bad("Die Zwei-Faktor-Anmeldung ist nicht eingeschaltet"));
    }
    Ok(Json(json!({ "codes": st.db.new_recovery_codes(uid)? })))
}

async fn list_devices(State(st): State<AppState>, Person(uid): Person, headers: HeaderMap) -> ApiResult<Value> {
    Ok(Json(json!({ "devices": st.db.devices(uid, &cookie(&headers, auth::COOKIE).unwrap_or_default())? })))
}

async fn end_device(State(st): State<AppState>, Person(uid): Person, Path(id): Path<String>) -> ApiResult<Value> {
    st.db.end_device(uid, &id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_users(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "users": st.db.users()? })))
}

async fn create_user(State(st): State<AppState>, _: Person, _: Confirmed, Json(l): Json<LoginInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_user(&l.username, &l.password)? })))
}

#[derive(Deserialize)]
struct PasswordInput {
    password: String,
}

async fn set_user_password(
    State(st): State<AppState>,
    _: Person,
    _: Confirmed,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(p): Json<PasswordInput>,
) -> ApiResult<Value> {
    st.db.set_password(id, &p.password)?;
    // everywhere else logged out, this browser stays logged in
    st.db.delete_sessions(id, cookie(&headers, auth::COOKIE).as_deref());
    Ok(Json(json!({ "ok": true })))
}

async fn delete_user(State(st): State<AppState>, Person(uid): Person, _: Confirmed, Path(id): Path<i64>) -> ApiResult<Value> {
    if uid == id {
        return Err(bad("Du kannst dich nicht selbst löschen"));
    }
    st.db.delete_user(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_tokens(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "tokens": st.db.api_tokens()? })))
}

#[derive(Deserialize)]
struct TokenInput {
    name: String,
    scope: String,
}

async fn create_token(State(st): State<AppState>, _: Person, _: Confirmed, Json(t): Json<TokenInput>) -> ApiResult<Value> {
    let (id, token) = st.db.create_api_token(&t.name, &t.scope)?;
    Ok(Json(json!({ "id": id, "token": token })))
}

async fn revoke_token(State(st): State<AppState>, _: Person, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.revoke_api_token(id)?;
    Ok(Json(json!({ "ok": true })))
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
    /// Weight of a full spool according to the filament type, if the spool has another one at the
    /// same price: most likely the rest was entered as its weight.
    full_g: Option<f64>,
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
        // stock value at purchase price; drying costs go into the prints
        remaining_value: remaining * s.purchase_per_g(),
        low: !s.archived && remaining < settings.low_stock_g,
        assigned,
        full_g: None,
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
    let types = st.db.filament_types()?;
    let full = |s: &Spool| {
        let t = crate::filament_types::type_of(&types, s)?;
        let wrong = !s.archived && !s.sealed && s.price > 0.0 && (s.initial_g - t.initial_g).abs() > 0.5 && t.initial_g >= s.remaining_g() && (s.price - t.price).abs() < 0.005;
        wrong.then_some(t.initial_g)
    };
    let spools: Vec<SpoolView> = st
        .db
        .spools(q.archived)?
        .into_iter()
        .map(|s| SpoolView { full_g: full(&s), ..spool_view(s, &settings, &assignments, &names) })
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
            "sealed": active.iter().filter(|s| s.spool.sealed).count(),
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
    /// Weight of the empty spool, stored with it. Missing = the one it has.
    empty_spool_g: Option<f64>,
}

async fn set_remaining(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<RemainingInput>) -> ApiResult<Value> {
    let spool = st.db.spool(id)?.ok_or_else(|| "Spule nicht gefunden".to_string())?;
    let remaining = match (r.remaining_g, r.gross_g) {
        (Some(g), _) => g,
        (None, Some(gross)) => {
            let empty = r.empty_spool_g.unwrap_or(spool.empty_spool_g);
            if gross < empty {
                return Err("Das Gesamtgewicht ist kleiner als die leere Rolle".to_string().into());
            }
            gross - empty
        }
        _ => return Err("remaining_g oder gross_g angeben".to_string().into()),
    };
    if let Some(g) = r.empty_spool_g {
        st.db.set_empty_weight(id, g)?;
    }
    st.db.set_remaining(id, remaining)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct FullWeightInput {
    initial_g: f64,
}

async fn set_full_weight(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<FullWeightInput>) -> ApiResult<Value> {
    st.db.set_full_weight(id, r.initial_g)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct AssignInput {
    printer: String,
    toolhead: i64,
    spool_id: Option<i64>,
}

async fn assign(State(st): State<AppState>, Json(a): Json<AssignInput>) -> ApiResult<Value> {
    // a spool sits in one toolhead only: it has to be taken out there first
    if let Some(id) = a.spool_id {
        if let Some(o) = st.db.assignments()?.into_iter().find(|o| o.spool_id == id) {
            if o.printer != a.printer || o.toolhead != a.toolhead {
                let name = printer_names(&st.db).get(&o.printer).cloned().unwrap_or(o.printer.clone());
                return Err(format!(
                    "Diese Spule ist schon {name} · T{} zugeordnet. Nimm sie dort zuerst heraus.",
                    o.toolhead + 1
                )
                .into());
            }
        }
    }
    st.db.assign(&a.printer, a.toolhead, a.spool_id, true)?;
    // filament the running (or a just finished) print used without spool goes onto this spool
    let backfilled = match a.spool_id {
        Some(id) => st.db.backfill_usage(&a.printer, a.toolhead, id)?,
        None => 0.0,
    };
    Ok(Json(json!({ "ok": true, "backfilled_g": backfilled })))
}

// ---------- revenue and costs ----------

#[derive(Deserialize)]
struct FinanceQuery {
    /// "2027-01" or "2027", default this month.
    period: Option<String>,
}

async fn get_finance(State(st): State<AppState>, Query(q): Query<FinanceQuery>) -> ApiResult<Value> {
    let today = chrono::Local::now().date_naive();
    let period = q.period.unwrap_or_else(|| today.format("%Y-%m").to_string());
    Ok(Json(crate::finance::summary(&st.db, &period, today)?))
}

async fn put_finance_settings(State(st): State<AppState>, Json(s): Json<crate::finance::FinanceSettings>) -> ApiResult<Value> {
    st.db.save_finance_settings(&s)?;
    Ok(Json(json!({ "ok": true })))
}

async fn create_expense(State(st): State<AppState>, Json(e): Json<crate::finance::ExpenseInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_expense(&e)? })))
}

async fn update_expense(State(st): State<AppState>, Path(id): Path<i64>, Json(e): Json<crate::finance::ExpenseInput>) -> ApiResult<Value> {
    st.db.update_expense(id, &e)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_expense(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_expense(id)?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- packaging material ----------

async fn list_packaging(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "materials": st.db.packaging()? })))
}

async fn create_packaging(State(st): State<AppState>, Json(m): Json<crate::packaging::MaterialInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_packaging(&m)? })))
}

async fn update_packaging(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<crate::packaging::MaterialInput>) -> ApiResult<Value> {
    st.db.update_packaging(id, &m)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_packaging(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_packaging(id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct Restock {
    amount: f64,
    /// Paid for all of it.
    total: f64,
}

async fn restock_packaging(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<Restock>) -> ApiResult<Value> {
    st.db.restock_packaging(id, r.amount, r.total)?;
    Ok(Json(json!({ "ok": true })))
}

/// What an order was packed with, all of it.
async fn put_order_packaging(State(st): State<AppState>, Path(id): Path<i64>, Json(list): Json<Vec<crate::packaging::UsedInput>>) -> ApiResult<Value> {
    st.db.set_order_packaging(id, &list)?;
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

    // stored printers in the order the user chose, then printers only seen live
    let mut all: Vec<String> = st.db.printers()?.into_iter().map(|p| p.name).collect();
    let mut fresh: Vec<String> = live
        .iter()
        // only printers: an availability message alone (e.g. of a chamber heater) is not enough
        .filter(|(k, l)| !all.contains(k) && l.state.get("printState").is_some())
        .map(|(k, _)| k.clone())
        .collect();
    fresh.sort();
    all.extend(fresh);

    let mut printers = Vec::new();
    for name in all {
        let lp = live.get(&name);
        let state = lp.map(|l| l.state.clone()).unwrap_or(Value::Null);
        let mut toolheads = Vec::new();
        // number of toolheads: live state, else as stored (also while the printer is off and
        // after a restart of Layra), else as many as were used so far, else 4 (Snapmaker U1)
        let stored = st.db.printer(&name).ok().flatten();
        // a Snapmaker (snapmaker2mqtt sends no count) always has the U1's four
        let snapmaker = state.get("source").and_then(Value::as_str).unwrap_or_else(|| {
            stored.as_ref().map(|p| p.source.as_str()).filter(|s| !s.is_empty()).unwrap_or("snapmaker")
        }) == "snapmaker";
        let heads = if snapmaker && state.is_object() {
            Some(crate::tracker::snapmaker_toolheads(&state))
        } else {
            state.get("toolheadCount").and_then(Value::as_i64)
        }
        .or(stored.as_ref().and_then(|p| p.toolheads))
        .or_else(|| if snapmaker { Some(4) } else { st.db.toolheads_used(&name) })
        .unwrap_or(4)
        .clamp(1, 8);
        for t in 0..heads {
            let loaded = state.get(format!("toolhead{t}FilamentLoaded")).and_then(Value::as_bool);
            let assigned = assignments.iter().find(|a| a.printer == name && a.toolhead == t);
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
                "color_name": g("FilamentColor").as_str().and_then(crate::db::normalize_color).map(|c| crate::colors::family(&c)),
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
            // printer power used for the estimate (own value, else the default)
            "power_w": stored.as_ref().and_then(|p| p.power_w).unwrap_or(settings.default_power_w)
                + stored.as_ref().filter(|p| p.cover).and_then(|p| p.cover_w).unwrap_or(0.0),
            "cover": stored.as_ref().is_some_and(|p| p.cover),
            "meter_includes_heater": stored.as_ref().is_some_and(|p| p.meter.includes_heater),
            "heater_metered": stored.as_ref().is_some_and(|p| !p.heater_meter.topic.is_empty()),
            "online": lp.is_some_and(|l| l.online),
            "source": state.get("source").cloned().unwrap_or_else(|| {
                json!(stored.as_ref().map(|p| p.source.as_str()).filter(|s| !s.is_empty()).unwrap_or("snapmaker"))
            }),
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
            "heater_meter": lp.filter(|l| l.heater_meter_updated.is_some()).map(|l| json!({
                "power_w": l.heater_meter_power,
                "seconds_since_update": l.heater_meter_updated.map(|t| t.elapsed().as_secs()),
            })),
        }));
    }
    Ok(Json(json!({ "printers": printers, "low_stock_g": settings.low_stock_g, "month": this_month(&st.db, &settings)? })))
}

/// Prints started since the first of the month, without private ones, and what they cost.
fn this_month(db: &Db, settings: &Settings) -> crate::db::DbResult<Value> {
    use chrono::{Datelike, Local, TimeZone, Utc};
    let first = Local::now().date_naive().with_day(1).and_then(|d| d.and_hms_opt(0, 0, 0)).unwrap_or_default();
    let first = Local.from_local_datetime(&first).earliest().map_or(first, |t| t.with_timezone(&Utc).naive_utc());
    let jobs = db.jobs_since(&first.format("%Y-%m-%dT%H:%M:%SZ").to_string())?;
    let cost: f64 = job_costs(db, &jobs, settings)?.iter().map(|(_, c)| c.total).sum();
    Ok(json!({ "prints": jobs.len(), "cost": crate::orders::round2(cost) }))
}

// ---------- jobs ----------

/// Costs of a job: measured energy if the printer's meter delivered data, else the estimate.
pub(crate) fn cost_of(db: &Db, j: &Job, filament: f64, settings: &Settings) -> calc::JobCost {
    let printer = db.printer(&j.printer).ok().flatten();
    let cover_w = if j.cover { printer.as_ref().and_then(|p| p.cover_w).unwrap_or(0.0) } else { 0.0 };
    let power = printer.as_ref().and_then(|p| p.power_w).unwrap_or(settings.default_power_w) + cover_w;
    let metered = j.meter_wh.map(|wh| calc::Metered {
        wh,
        includes_heater: printer.as_ref().is_some_and(|p| p.meter.includes_heater),
    });
    calc::job_cost(filament, j.print_duration, power, j.heater_wh, metered, settings)
}

/// The filament of each of these prints and what it cost.
pub(crate) fn job_costs(db: &Db, jobs: &[Job], settings: &Settings) -> crate::db::DbResult<Vec<(Vec<crate::db::Usage>, calc::JobCost)>> {
    let ids: Vec<i64> = jobs.iter().map(|j| j.id).collect();
    let one = |j: &Job| {
        let usages = db.usages(j.id)?;
        let cost = cost_of(db, j, usages.iter().map(|u| u.cost).sum(), settings);
        Ok((usages, cost))
    };
    db.many(&[(Of::Job, &ids)], || jobs.iter().map(one).collect())
}

#[derive(Deserialize)]
struct JobQuery {
    limit: Option<u32>,
    /// Only archived prints or only the others (left out = all).
    archived: Option<bool>,
    /// Only prints of this model.
    model: Option<i64>,
    /// Only prints that can still go into an order.
    #[serde(default)]
    free: bool,
}

async fn list_jobs(State(st): State<AppState>, Query(q): Query<JobQuery>) -> ApiResult<Value> {
    let settings = st.db.settings();
    let names = printer_names(&st.db);
    let spools: BTreeMap<i64, Spool> = st.db.spools(true)?.into_iter().map(|s| (s.id, s)).collect();
    let job_orders: BTreeMap<i64, i64> = st.db.job_orders()?.into_iter().collect();
    let stocked: BTreeMap<i64, i64> = st.db.stocked_jobs()?.into_iter().collect();
    let splits = st.db.job_splits()?;
    let articles: BTreeMap<i64, String> = st.db.products()?.into_iter().map(|p| (p.id, p.name)).collect();
    let split_files: std::collections::HashSet<&str> = splits.iter().map(|s| s.1.as_str()).filter(|f| !f.is_empty()).collect();
    let splits: BTreeMap<i64, Vec<Value>> = splits
        .iter()
        .map(|(id, _, parts)| {
            let named = parts.iter().filter_map(|p| Some(json!({ "name": articles.get(&p.product_id)?, "pieces": p.pieces, "share": p.share * 100.0 })));
            (*id, named.collect())
        })
        .collect();
    let job_models = st.db.job_models()?;
    let models: BTreeMap<i64, crate::library::Model> = st.db.models()?.into_iter().map(|m| (m.id, m)).collect();
    let mut jobs = Vec::new();
    let (mut sum_g, mut sum_cost, mut sum_secs) = (0.0, 0.0, 0.0);
    // private prints are shown, but not part of the sums
    let (mut own, mut own_g, mut own_cost) = (0, 0.0, 0.0);
    let limit = q.limit.unwrap_or(200).min(5000);
    let list = match q {
        JobQuery { model: Some(m), .. } => st.db.jobs_of_model(m, limit)?,
        JobQuery { free: true, .. } => st.db.jobs_free(limit)?,
        JobQuery { archived: Some(a), .. } => st.db.jobs_archived(a, limit)?,
        _ => st.db.jobs(limit)?,
    };
    let costs = job_costs(&st.db, &list, &settings)?;
    for (j, (usages, cost)) in list.into_iter().zip(costs) {
        let grams: f64 = usages.iter().map(|u| u.grams).sum();
        if j.private {
            own += 1;
            own_g += grams;
            own_cost += cost.total;
        } else {
            sum_g += grams;
            sum_cost += cost.total;
            sum_secs += j.print_duration;
        }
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
            "stocked": stocked.get(&j.id).copied().unwrap_or(0),
            "split": splits.get(&j.id),
            "split_file": split_files.contains(j.filename.as_str()),
            "model_id": job_models.get(&j.id),
            "model_name": job_models.get(&j.id).and_then(|m| models.get(m)).map(|m| m.name.clone()),
            "model_preview": job_models.get(&j.id).and_then(|m| models.get(m)).is_some_and(|m| m.has_preview),
            "id": j.id,
            "printer": j.printer,
            "printer_name": names.get(&j.printer).cloned().unwrap_or_else(|| j.printer.clone()),
            "filename": j.filename,
            "manual": j.manual,
            "archived": j.archived,
            "private": j.private,
            "cover": j.cover,
            "layer_mm": j.layer_mm,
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
        "private": { "count": own, "grams": own_g, "cost": own_cost },
        "archived_count": st.db.archived_jobs_count()?,
    })))
}

#[derive(Deserialize)]
struct JobUpdate {
    note: String,
    /// Printed with the active cover (left out = unchanged).
    #[serde(default)]
    cover: Option<bool>,
    /// 0 = not known (left out = unchanged).
    #[serde(default)]
    layer_mm: Option<f64>,
}

async fn update_job(State(st): State<AppState>, Path(id): Path<i64>, Json(u): Json<JobUpdate>) -> ApiResult<Value> {
    if u.layer_mm.is_some_and(|mm| !(0.0..=1.0).contains(&mm)) {
        return Err(bad("Die Schichthöhe muss zwischen 0 und 1 mm liegen"));
    }
    st.db.set_job_note(id, &u.note)?;
    if let Some(c) = u.cover {
        st.db.set_job_cover(id, c)?;
    }
    if let Some(mm) = u.layer_mm {
        st.db.set_job_layer(id, mm)?;
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ArchiveJobs {
    ids: Vec<i64>,
    archived: bool,
}

async fn archive_jobs(State(st): State<AppState>, Json(a): Json<ArchiveJobs>) -> ApiResult<Value> {
    st.db.set_jobs_archived(&a.ids, a.archived)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PrivateJobs {
    ids: Vec<i64>,
    private: bool,
}

async fn private_jobs(State(st): State<AppState>, Json(p): Json<PrivateJobs>) -> ApiResult<Value> {
    crate::article_prints::set_private(&st.db, &p.ids, p.private)?;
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

#[derive(Deserialize)]
struct MaterialInput {
    name: String,
    density: f64,
    /// Needs a heated chamber (left out = unchanged).
    #[serde(default)]
    heater: Option<bool>,
}

async fn put_material(State(st): State<AppState>, Json(m): Json<MaterialInput>) -> ApiResult<Value> {
    st.db.upsert_material(&m.name, m.density, m.heater)?;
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
    /// Own meter of the chamber heater.
    #[serde(default)]
    heater_meter: MeterConfig,
    /// Active cover installed (left out = unchanged).
    #[serde(default)]
    cover: Option<bool>,
    #[serde(default)]
    cover_w: Option<f64>,
}

async fn update_printer(State(st): State<AppState>, Path(name): Path<String>, Json(p): Json<PrinterUpdate>) -> ApiResult<Value> {
    st.db.update_printer(
        &name,
        &p.display_name,
        p.power_w.filter(|w| *w > 0.0),
        p.heater_w.filter(|w| *w > 0.0),
        &p.meter,
        &p.heater_meter,
    )?;
    if let Some(c) = p.cover {
        st.db.set_printer_cover(&name, c, p.cover_w)?;
    }
    st.meters_changed.notify_one();
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PrinterOrder {
    names: Vec<String>,
}

async fn order_printers(State(st): State<AppState>, Json(o): Json<PrinterOrder>) -> ApiResult<Value> {
    st.db.set_printer_order(&o.names)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_printer(State(st): State<AppState>, Path(name): Path<String>) -> ApiResult<Value> {
    st.db.delete_printer(&name)?;
    st.live.write().unwrap_or_else(|p| p.into_inner()).remove(&name);
    Ok(Json(json!({ "ok": true })))
}

async fn calculate(State(st): State<AppState>, Json(mut req): Json<CalcRequest>) -> ApiResult<calc::CalcResult> {
    req.fees = match req.channel.as_deref() {
        Some("ebay") => Some(st.db.ebay_settings().channel_fees()),
        Some("etsy") => Some(st.db.etsy_settings().channel_fees()),
        _ => None,
    };
    Ok(Json(crate::power_stats::calculate(&st.db, &req, &st.db.settings())))
}

/// Learned power per printer and material (Kalkulator).
async fn power_stats(State(st): State<AppState>) -> ApiResult<Value> {
    let s = crate::power_stats::stats(&st.db);
    let finished = st.db.finished_jobs_count(900.0).unwrap_or(0);
    let measured = crate::power_stats::samples(&st.db).map(|v| v.len()).unwrap_or(0);
    Ok(Json(json!({ "rows": s.rows, "min_prints": crate::power_stats::MIN_PRINTS, "finished": finished, "measured": measured, "heater_missing": crate::power_stats::heater_gaps(&st.db)? })))
}

// ---------- orders & invoices ----------

use crate::orders::{Company, InvoiceInput, ItemInput, OrderInput, ProductInput};

/// `cost` is the production cost of the positions, `fees` the eBay fees, `packaging` the material
/// it and its pieces were packed with (internal only, never on an invoice); the profit is what is left.
fn order_summary(db: &Db, ebay: &crate::ebay::EbaySettings, o: &crate::orders::Order) -> Value {
    let items = db.items(o.id).unwrap_or_default();
    let total: f64 = items.iter().map(|i| i.total()).sum();
    let cost: f64 = items.iter().map(|i| i.cost * i.quantity).sum();
    let used = [db.order_packaging(o.id), db.order_piece_packaging(o.id)];
    let packaging: f64 = used.into_iter().flat_map(Result::unwrap_or_default).map(|u| u.amount * u.price).sum();
    let fees = db.order_fees(o.id, ebay);
    let fee = fees.as_ref().map(|f| f.amount).unwrap_or(0.0);
    json!({
        "order": o,
        "number": crate::orders::order_number(o.id),
        "items": items.len(),
        "total": total,
        "cost": cost,
        "fees": fees,
        "packaging": crate::orders::round2(packaging),
        "profit": crate::orders::round2(total - cost - packaging - fee),
    })
}

async fn list_orders(State(st): State<AppState>) -> ApiResult<Value> {
    let ebay = st.db.ebay_settings();
    let orders = st.db.each_order(&st.db.orders()?, |o| Ok(order_summary(&st.db, &ebay, o)))?;
    Ok(Json(json!({ "orders": orders })))
}

async fn create_order(State(st): State<AppState>, Json(o): Json<OrderInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_order(&o)? })))
}

async fn get_order(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let o = st.db.order(id)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())?;
    let mut view = st.db.each_order(&[o], |o| order_view(&st.db, o))?;
    Ok(Json(view.remove(0)))
}

/// Everything the page of an order shows.
fn order_view(db: &Db, o: &crate::orders::Order) -> crate::db::DbResult<Value> {
    let id = o.id;
    let items: Vec<Value> = db
        .items(id)?
        .into_iter()
        .map(|i| {
            let total = i.total();
            json!({ "item": i, "total": total })
        })
        .collect();
    let ebay = db.ebay_settings();
    let mut v = order_summary(db, &ebay, o);
    v["positions"] = json!(items);
    v["invoices"] = json!(db.order_invoices(id)?);
    v["files"] = json!(db.files(id)?);
    v["mails"] = json!(db.mail_log(id)?);
    v["inbox"] = json!(db.order_inbox(id)?);
    v["mail_ready"] = json!(db.mail_settings().configured());
    v["ebay"] = json!(db.ebay_listing(id));
    v["ebay_ready"] = json!(ebay.ready());
    v["ebay_auto"] = json!(ebay.auto);
    v["ship_labels"] = json!(db.ship_labels(id)?);
    let purchase = db.ebay_order_for(id);
    v["ebay_order"] = json!(purchase);
    if let Some(e) = purchase {
        v["ebay_order"]["url"] = json!(crate::ebay_orders::order_url(&e.ebay_order_id, ebay.sandbox));
        v["ebay_order"]["asked_by"] = json!(e.asked_by_other(&o.customer_name));
    }
    v["etsy_order"] = json!(db.etsy_order_for(id));
    v["carriers"] = json!(crate::ebay_orders::CARRIERS.iter().map(|(k, n)| json!({ "code": k, "name": n })).collect::<Vec<_>>());
    v["ebay_price"] = json!(crate::ebay::texts(&ebay, db, o).ok().map(|t| t.2));
    v["flow"] = json!(crate::workflow::flow(db, o)?);
    v["wishes"] = json!(crate::article_requests::wishes(db, o)?);
    let shipping = db.order_shipping(id);
    v["shipping_id"] = json!(shipping);
    let (carrier, tracking) = db.order_parcel(id)?;
    v["shipment"] = json!({ "carrier": carrier, "tracking": tracking });
    v["parcel"] = json!(crate::parcel::advise(db, &db.order_load(id)?, shipping)?);
    v["letter"] = json!(!db.letter_text(id)?.is_empty());
    v["packing"] = json!(crate::packaging::packing(db, id)?);
    v["spools"] = json!(crate::workflow::spools_to_load(db, o)?);
    let same = crate::workflow::same_parcel(db, o)?;
    v["same_parcel"] = json!(same.iter().map(|x| json!({ "id": x.id, "number": crate::orders::order_number(x.id), "title": x.title })).collect::<Vec<_>>());
    // models of ordered articles that have to be printed
    let mut models = Vec::new();
    for i in db.items(id)?.iter().filter(|i| i.to_print) {
        let Some(p) = i.product_id else { continue };
        // a variant may be another part than the article
        let own = i.variant_id.map(|v| db.variant(v)).transpose()?.flatten().and_then(|v| v.model_id);
        if let Some(m) = own.map(|m| db.model(m)).transpose()?.flatten() {
            models.push(json!({ "product_id": p, "model_id": m.id, "name": m.file_name }));
        } else if let Some(m) = db.product_model(p)? {
            models.push(json!({ "product_id": p, "name": m.name }));
        }
    }
    v["models"] = json!(models);
    // what the slicer or the estimate says about each position, for the owner only
    v["calcs"] = json!(db.order_calcs(id)?.iter().map(|(item, c)| json!({
        "item_id": item, "source": c.source, "edited": c.edited, "hours": c.hours, "quantity": c.quantity,
        "filaments": c.filaments, "files": c.files, "prints": c.prints, "printed": c.printed,
        "real": c.printed.map(|p| p + c.work_per_piece() * c.quantity.max(1) as f64),
        "cost": c.result.as_ref().map(|r| r.total_cost), "price": c.result.as_ref().map(|r| r.price),
    })).collect::<Vec<_>>());
    Ok(v)
}

/// What waits for the owner, over all orders.
async fn get_todo(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "todo": crate::workflow::todo(&st.db)?, "inbox": inbox_state(&st.db)?, "version": env!("CARGO_PKG_VERSION") })))
}

async fn get_automation(State(st): State<AppState>) -> ApiResult<crate::workflow::Automation> {
    Ok(Json(st.db.automation()))
}

async fn put_automation(State(st): State<AppState>, Json(a): Json<crate::workflow::Automation>) -> ApiResult<Value> {
    let min = crate::retention::MIN_DAYS;
    if (1..min).contains(&a.delete_requests_after) {
        return Err(bad(format!("Anfragen lassen sich frühestens nach {min} Tagen löschen")));
    }
    if !crate::holidays::known(&a.holidays) {
        return Err(bad("Dieses Bundesland gibt es nicht"));
    }
    st.db.save_automation(&a)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct StepTick {
    step: String,
    #[serde(default = "yes")]
    done: bool,
    /// Step "bestand": put the pieces back on stock.
    #[serde(default)]
    book: bool,
    /// Step "nachdruck": only this position (left out = everything).
    #[serde(default)]
    item_id: Option<i64>,
}

/// Ticks a step of an order off or takes the tick away.
async fn tick_step(State(st): State<AppState>, Path(id): Path<i64>, Json(t): Json<StepTick>) -> ApiResult<Value> {
    if t.book && t.step == "bestand" {
        for product in crate::workflow::back_on_stock(&st.db, id)? {
            if let Some(e) = sync_if_listed(&st.db, product).await {
                tracing::warn!("eBay: Artikel {product} nach der Rückgabe: {e}");
            }
        }
    }
    let mut stock = 0;
    if t.step == "nachdruck" && t.done {
        stock = crate::workflow::reprint(&st.db, id, t.item_id)?;
    } else {
        crate::workflow::tick(&st.db, id, &t.step, t.done)?;
    }
    let o = st.db.order(id)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())?;
    Ok(Json(json!({ "status": o.status, "stock": stock, "flow": crate::workflow::flow(&st.db, &o)? })))
}

async fn reopen_order(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    crate::workflow::reopen(&st.db, id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct JobOrder {
    order_id: Option<i64>,
}

/// Links a print to an order without making it a position.
async fn put_job_order(State(st): State<AppState>, Path(id): Path<i64>, Json(j): Json<JobOrder>) -> ApiResult<Value> {
    crate::workflow::link_print(&st.db, id, j.order_id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct JobPart {
    item_id: Option<i64>,
}

/// Which part of its order a print is for.
async fn put_job_part(State(st): State<AppState>, Path(id): Path<i64>, Json(j): Json<JobPart>) -> ApiResult<Value> {
    crate::workflow::choose_part(&st.db, id, j.item_id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct JobStock {
    skip: bool,
}

/// The owner does not want a print on stock: it leaves the to-do list.
async fn put_job_stock(State(st): State<AppState>, Path(id): Path<i64>, Json(j): Json<JobStock>) -> ApiResult<Value> {
    st.db.skip_stock(id, j.skip)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_job_split(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(crate::job_split::proposal(&st.db, id)?))
}

#[derive(Deserialize)]
struct JobSplit {
    parts: Vec<crate::job_split::PartInput>,
    /// Only work out the shares.
    #[serde(default)]
    preview: bool,
}

/// Divides a print among several articles; eBay follows in the background.
async fn split_job(State(st): State<AppState>, Path(id): Path<i64>, Json(s): Json<JobSplit>) -> ApiResult<Value> {
    if s.preview {
        return Ok(Json(crate::job_split::preview(&st.db, id, &s.parts)?));
    }
    let orders: Vec<String> = crate::job_split::split(&st.db, id, &s.parts)?.into_iter().map(crate::orders::order_number).collect();
    Ok(Json(json!({ "orders": orders })))
}

// ---------- sliced files ----------

/// Values of a file from the slicer, read in the background: it can be large.
async fn read_slice(name: String, data: Vec<u8>) -> Result<(Vec<u8>, Option<crate::slicer::Sliced>), ApiError> {
    tokio::task::spawn_blocking(move || {
        let s = crate::slicer::read(&name, &data);
        (data, s)
    })
    .await
    .map_err(|e| bad(e.to_string()))
}

#[derive(Deserialize)]
struct SliceMode {
    #[serde(default)]
    mode: String,
}

/// What the files of an article say: pieces, print time, filament, cost and price from the slicer,
/// the sizes of its parts from the models. Nothing is stored.
async fn read_slices(State(st): State<AppState>, Query(q): Query<SliceMode>, mut mp: Multipart) -> ApiResult<Value> {
    let (mut files, mut models) = (Vec::new(), Vec::new());
    while let Some(field) = mp.next_field().await.map_err(upload_error)? {
        let name = field.file_name().unwrap_or("datei").to_string();
        let bytes = field.bytes().await.map_err(upload_error)?;
        let (data, sliced) = read_slice(name.clone(), bytes.to_vec()).await?;
        // the same part may be there as project and as STL
        let part = crate::workflow::part_name(&name).to_lowercase();
        if crate::preview::is_model(&name) && !models.iter().any(|(n, _)| *n == part) {
            let sizes = crate::preview::parts_async(name.clone(), data).await.unwrap_or_default();
            if !sizes.is_empty() {
                models.push((part, sizes));
            }
        }
        files.extend(sliced.map(|s| (name, s)));
    }
    let read = crate::article_prints::from_files(&st.db, &files, &q.mode)?;
    if read.as_ref().is_some_and(|f| f.mode != "teile") {
        models.truncate(1);
    }
    let parts: Vec<_> = models.into_iter().flat_map(|(_, sizes)| sizes).collect();
    let mut v = read.map_or_else(|| json!({ "calc": null }), |f| json!(f));
    v["parts"] = json!(crate::parcel::grouped(&parts));
    Ok(Json(v))
}

#[derive(Deserialize)]
struct ArticleParcel {
    calc: Option<crate::item_calc::ItemCalc>,
    /// As `read_slices` measured them, left out = those of the article's model.
    #[serde(default)]
    parts: Vec<crate::parcel::Goods>,
    product_id: Option<i64>,
}

/// Which shipping methods one piece of an article fits.
async fn article_parcel(State(st): State<AppState>, Json(a): Json<ArticleParcel>) -> ApiResult<crate::parcel::Advice> {
    let parts = match a.product_id {
        Some(p) if a.parts.is_empty() => st.db.product_parts(p)?,
        _ => a.parts,
    };
    let load = crate::parcel::article_load(a.calc.as_ref(), &parts, 1);
    Ok(Json(crate::parcel::advise(&st.db, &load, None)?))
}

/// Calculates one print of an article again, e.g. with other pieces or postage. Nothing is stored.
async fn calc_print(State(st): State<AppState>, Json(mut c): Json<crate::item_calc::ItemCalc>) -> ApiResult<crate::item_calc::ItemCalc> {
    c.quantity = c.quantity.clamp(1, 10_000);
    c.result = Some(crate::item_calc::compute(&st.db, &c));
    Ok(Json(c))
}

#[derive(Deserialize)]
struct SliceInput {
    files: Vec<i64>,
    /// Position the files are for, if it is not clear.
    #[serde(default)]
    item_id: Option<i64>,
    /// Pieces that come out of the files together (left out = as the files say).
    #[serde(default)]
    pieces: Option<usize>,
}

/// Takes print time and filament of sliced files of the order into the position they are for.
async fn slice_order(State(st): State<AppState>, Path(id): Path<i64>, Json(s): Json<SliceInput>) -> ApiResult<Value> {
    let files = sliced_files(&st.db, id, &s.files).await?;
    if files.is_empty() {
        return Err(bad("In der Datei stehen keine Werte vom Slicer. Nimm den G-Code oder das Projekt, nachdem du es geslict hast."));
    }
    Ok(Json(take_slice(&st.db, id, &files, s.item_id, s.pieces.filter(|p| *p > 0)).await?))
}

/// Values of the files that were sliced, read once and kept with the file.
async fn sliced_files(db: &Arc<Db>, order_id: i64, ids: &[i64]) -> Result<Vec<(String, crate::slicer::Sliced)>, ApiError> {
    let mut out = Vec::new();
    for id in ids.iter().take(20) {
        let Some((f, data)) = db.file(*id)?.filter(|(f, _)| f.order_id == order_id) else { return Err(bad("Datei nicht gefunden")) };
        if let Some(s) = f.sliced {
            out.push((f.name, s));
            continue;
        }
        let name = f.name.clone();
        let read = tokio::task::spawn_blocking(move || crate::slicer::read(&name, &data)).await.map_err(|e| bad(e.to_string()))?;
        if let Some(s) = read {
            db.set_file_sliced(*id, &s)?;
            out.push((f.name, s));
        }
    }
    Ok(out)
}

fn choices(items: &[&crate::orders::Item]) -> Vec<Value> {
    items.iter().map(|i| json!({ "id": i.id, "name": i.description.lines().next().unwrap_or("") })).collect()
}

/// Files dropped on an order in one go: each goes to the position with its name if there are several.
/// If one of them fits none, nothing is taken over and `parts` says what is known of each file.
async fn take_slices(db: &Arc<Db>, order_id: i64, files: &[(String, crate::slicer::Sliced)]) -> Result<Value, ApiError> {
    let items = db.items(order_id)?;
    let mut groups: Vec<(i64, Vec<(String, crate::slicer::Sliced)>)> = Vec::new();
    let of: Vec<Option<i64>> = files.iter().map(|f| crate::workflow::item_for_file(&items, &f.0)).collect();
    let list = crate::workflow::print_items(&items);
    if files.len() > 1 && list.len() > 1 && of.contains(&None) {
        let parts: Vec<Value> = files.iter().zip(&of).map(|(f, id)| json!({ "file": f.0, "item_id": id })).collect();
        return Ok(json!({ "files": files.iter().map(|f| &f.0).collect::<Vec<_>>(), "parts": parts, "choose": choices(&list) }));
    }
    for (f, id) in files.iter().zip(of) {
        let Some(id) = id else { return take_slice(db, order_id, files, None, None).await };
        match groups.iter_mut().find(|g| g.0 == id) {
            Some(g) => g.1.push(f.clone()),
            None => groups.push((id, vec![f.clone()])),
        }
    }
    if groups.len() < 2 {
        return take_slice(db, order_id, files, None, None).await;
    }
    let mut last = Value::Null;
    for (id, files) in &groups {
        last = take_slice(db, order_id, files, Some(*id), None).await?;
    }
    last["positions"] = json!(groups.len());
    Ok(last)
}

/// The price changes only while no quote is out. Several positions the files could be for come
/// back as `choose`; an order without a position gets one.
async fn take_slice(
    db: &Arc<Db>,
    order_id: i64,
    files: &[(String, crate::slicer::Sliced)],
    item_id: Option<i64>,
    pieces: Option<usize>,
) -> Result<Value, ApiError> {
    use crate::item_calc::ItemCalc;
    use crate::workflow::{item_for_file, part_name, price_open, print_items};
    let o = db.order(order_id)?.ok_or_else(|| bad("Auftrag nicht gefunden"))?;
    let price_open = price_open(db, &o)?;
    let items = db.items(order_id)?;
    let names: Vec<&str> = files.iter().map(|f| f.0.as_str()).collect();
    let first = names.first().copied().unwrap_or("");
    let spools = db.spools(false)?;
    let ebay = db.ebay_settings();
    let blank = || {
        let channel = if ebay.fee_all_orders { "ebay" } else { "direkt" };
        ItemCalc { channel: channel.into(), shipping: if channel == "ebay" { db.cheapest_shipping() } else { 0.0 }, per_piece_sale: false, ..Default::default() }
    };
    let item = match item_id.or_else(|| item_for_file(&items, first)) {
        Some(id) => Some(items.iter().find(|i| i.id == id && !i.discount).cloned().ok_or_else(|| bad("Position nicht gefunden"))?),
        None => None,
    };
    let list = print_items(&items);
    if item.is_none() && !list.is_empty() {
        return Ok(json!({ "files": names, "choose": choices(&list) }));
    }
    if item.is_none() && !price_open {
        return Ok(json!({ "files": names, "choose": [] }));
    }
    let mut calc = match &item {
        Some(i) => match db.item_calc(i.id)? {
            Some(c) => c,
            None => rebuild_calc(db, order_id, i).await.unwrap_or_else(blank),
        },
        None => blank(),
    };
    let on_plate = pieces.or_else(|| files.iter().map(|(_, s)| s.pieces).sum());
    calc.quantity = item.as_ref().map(|i| i.count().round().max(1.0) as u32).unwrap_or(on_plate.unwrap_or(1) as u32).clamp(1, 10_000);
    crate::slicer::apply(&mut calc, files, pieces, &spools);
    calc.note = format!("Druckzeit und Filament aus {}, eingelesen am {}.", names.join(", "), chrono::Local::now().format("%d.%m.%Y"));
    let result = crate::item_calc::compute(db, &calc);
    let old = item.as_ref().map(|i| i.unit_price);
    let (id, price) = match &item {
        Some(i) => {
            let price = if price_open && result.price > 0.0 { result.price_per_piece * i.pieces.max(1) as f64 } else { i.unit_price };
            let input = ItemInput {
                job_id: i.job_id,
                description: i.description.clone(),
                quantity: Some(i.quantity),
                unit_price: price,
                cost: crate::orders::round2(result.cost_per_piece * i.pieces.max(1) as f64),
            };
            db.update_item(i.id, &input)?;
            (i.id, price)
        }
        None => {
            let filaments: Vec<&str> = calc.filaments.iter().map(|f| f.label.as_str()).collect();
            let name = part_name(first);
            let input = ItemInput {
                job_id: None,
                description: format!("3D-Druck: {name}\n{}", filaments.join(", ")),
                quantity: Some(calc.quantity as f64),
                unit_price: result.price_per_piece,
                cost: crate::orders::round2(result.cost_per_piece),
            };
            (db.add_item(order_id, &input)?, result.price_per_piece)
        }
    };
    let calc = db.save_item_calc(id, calc)?;
    Ok(json!({
        "files": names, "item_id": id, "created": item.is_none(), "calc": calc, "price_old": old, "price": price,
        "price_kept": !price_open, "suggested": result.price_per_piece,
        "shortage": crate::slicer::shortage(std::slice::from_ref(&calc), &spools),
    }))
}

async fn update_order(State(st): State<AppState>, Path(id): Path<i64>, Json(o): Json<OrderInput>) -> ApiResult<Value> {
    let status = || Ok::<_, String>(st.db.order(id)?.map(|x| x.status).unwrap_or_default());
    let was = status()?;
    st.db.update_order(id, &o)?;
    let is = status()?;
    if was == "storniert" && is != was {
        crate::workflow::take_up(&st.db, id)?;
    }
    crate::workflow::take_from_stock(&st.db, id)?;
    if is != was {
        crate::customer_mails::update(&st.db, id, When::Soon);
    }
    // a cancelled order must not stay buyable on eBay
    let mut ebay_ended = false;
    if is == "storniert" && st.db.ebay_listing(id).is_some_and(|l| l.status == "aktiv") {
        match crate::ebay::end_listing(&st.db, id).await {
            Ok(_) => ebay_ended = true,
            Err(e) => return Err(format!("Auftrag gespeichert, aber das eBay-Angebot ließ sich nicht beenden: {e}").into()),
        }
    }
    Ok(Json(json!({ "ok": true, "ebay_ended": ebay_ended })))
}

async fn delete_order(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    // nobody should buy what Layra no longer knows
    if st.db.ebay_listing(id).is_some_and(|l| l.status == "aktiv") {
        crate::ebay::end_listing(&st.db, id).await?;
    }
    st.db.delete_order(id)?;
    Ok(Json(json!({ "ok": true })))
}

/// Readable name of a print file: "gehaeuse_v3.gcode" → "gehaeuse v3".
pub(crate) fn print_name(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let lower = base.to_lowercase();
    let stem = [".gcode.3mf", ".gcode", ".3mf", ".bgcode", ".stl", ".obj", ".step", ".stp"]
        .iter()
        .find(|e| lower.ends_with(*e))
        .map_or(base, |e| &base[..base.len() - e.len()]);
    stem.replace(['_', '-'], " ").trim().to_string()
}

async fn add_item(State(st): State<AppState>, Path(id): Path<i64>, Json(mut body): Json<Value>) -> ApiResult<Value> {
    // the calculator sends how it calculated the position (kept internal)
    let calc = body.as_object_mut().and_then(|o| o.remove("calc")).filter(|c| !c.is_null());
    let i: ItemInput = serde_json::from_value(body).map_err(|e| bad(e.to_string()))?;
    let item = add_item_to(&st.db, id, i)?;
    if let Some(c) = calc {
        let c: crate::item_calc::ItemCalc = serde_json::from_value(c).map_err(|e| bad(e.to_string()))?;
        st.db.save_item_calc(item, c)?;
    }
    Ok(Json(json!({ "id": item })))
}

/// Why the price of a position should not change by itself: hard (running eBay listing) or
/// soft (quote sent, invoice written; asks first).
fn price_lock(db: &Db, order_id: i64) -> (Option<String>, Option<String>) {
    if db.ebay_listing(order_id).is_some_and(|l| l.status == "aktiv") {
        return (Some("Der Auftrag läuft gerade als eBay-Angebot. Beende es zuerst, sonst passt der Preis bei eBay nicht mehr. Die Kosten kannst du trotzdem übernehmen.".into()), None);
    }
    let order = db.order(order_id).ok().flatten();
    if db.order_invoice(order_id).ok().flatten().is_some() {
        return (None, Some("Zu diesem Auftrag gibt es schon eine Rechnung. Sie bleibt unverändert.".into()));
    }
    if order.is_some_and(|o| o.status == "angebot") {
        return (None, Some("Das Angebot ist schon verschickt. Der Kunde kennt den alten Preis.".into()));
    }
    (None, None)
}

async fn get_item_calc(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let (order_id, _) = st.db.item_order(id)?;
    let item = st.db.items(order_id)?.into_iter().find(|i| i.id == id).ok_or_else(|| bad("Position nicht gefunden"))?;
    let (hard, soft) = price_lock(&st.db, order_id);
    let mut calc = st.db.item_calc(id)?;
    let mut rebuilt = false;
    if calc.is_none() {
        // positions from before 2.52.0: calculate again from what the order still knows
        calc = rebuild_calc(&st.db, order_id, &item).await;
        if let Some(c) = calc.as_mut() {
            c.result = Some(crate::item_calc::compute(&st.db, c));
            rebuilt = true;
        }
    }
    Ok(Json(json!({ "calc": calc, "rebuilt": rebuilt, "item": item, "locked": hard, "warn": soft })))
}

/// Calculation of a position that has none stored: a tracked print from its real data, a shop
/// request from its 3D file and the material, colors and quality in the description.
async fn rebuild_calc(db: &Db, order_id: i64, item: &crate::orders::Item) -> Option<crate::item_calc::ItemCalc> {
    let today = chrono::Local::now().format("%d.%m.%Y").to_string();
    if let Some(job) = item.job_id.and_then(|j| db.job(j).ok().flatten()) {
        let mut c = crate::item_calc::from_job(db, &job, item.count().round().max(1.0) as u32).ok()?;
        c.per_piece_sale = false;
        c.note = format!("Nachgerechnet am {today} aus dem erfassten Druck „{}“ mit deinen heutigen Einstellungen.", job.filename);
        return Some(c);
    }
    // shop request: "3D-Druck: name\nPLA, Schwarz (1), Weiß (2), Qualität Standard\nca. 135 × 208 × 4 mm"
    let order = db.order(order_id).ok().flatten()?;
    if order.source != "shop" {
        return None;
    }
    let line = item.description.lines().nth(1)?;
    let parts: Vec<&str> = line.split(", ").map(str::trim).collect();
    let quality_name = parts.last()?.strip_prefix("Qualität ")?.trim();
    let material = parts.first()?.to_string();
    let colors: Vec<String> = parts[1..parts.len() - 1]
        .iter()
        .map(|c| c.rsplit_once(" (").filter(|(_, n)| n.ends_with(')')).map(|(c, _)| c).unwrap_or(c).to_string())
        .collect();
    let shop = db.shop_settings();
    let quality = shop.qualities.iter().find(|q| q.name.eq_ignore_ascii_case(quality_name) || q.key.eq_ignore_ascii_case(quality_name))?;
    let models: Vec<_> = db
        .files(order_id)
        .ok()?
        .into_iter()
        .filter(|f| crate::preview::is_model(&f.name))
        .collect();
    let name = item.description.lines().next().unwrap_or("").trim_start_matches("3D-Druck:").trim();
    let own = models.iter().find(|f| print_name(&f.name) == name).or(models.first())?;
    let (file, data) = db.file(own.id).ok().flatten()?;
    let m = crate::preview::measure_async(file.name.clone(), data).await.ok()?;
    let req = crate::shop::EstimateRequest {
        volume_mm3: m.volume_mm3,
        area_mm2: m.area_mm2,
        size_mm: m.size_mm,
        material,
        color: colors.first().cloned().unwrap_or_default(),
        colors: if colors.len() > 1 { colors } else { Vec::new() },
        quality: quality.key.clone(),
        quantity: item.quantity.round().max(1.0) as u32,
    };
    let mut c = run_estimate(db, &req).ok()?.calc?;
    c.note = format!("Nachgerechnet am {today} aus „{}“ mit deinen heutigen Einstellungen. {}", file.name, c.note);
    Some(c)
}

#[derive(Deserialize)]
struct ItemCalcInput {
    calc: crate::item_calc::ItemCalc,
    /// "" = only calculate, "cost" = take over the cost, "price" = price and cost.
    #[serde(default)]
    apply: String,
}

/// Calculates a position again with changed values (e.g. from the slicer); with `apply` it
/// takes over the cost or price and cost and stores the calculation.
async fn put_item_calc(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<ItemCalcInput>) -> ApiResult<Value> {
    let (order_id, discount) = st.db.item_order(id)?;
    if discount {
        return Err(bad("Diese Position kommt vom Rabattcode"));
    }
    let item = st.db.items(order_id)?.into_iter().find(|i| i.id == id).ok_or_else(|| bad("Position nicht gefunden"))?;
    let mut calc = r.calc;
    calc.quantity = calc.quantity.clamp(1, 10_000);
    calc.filaments.truncate(16);
    let result = crate::item_calc::compute(&st.db, &calc);
    if r.apply.is_empty() {
        return Ok(Json(json!({ "result": result })));
    }
    if result.total_cost <= 0.0 || result.price <= 0.0 {
        return Err(bad("Trag zuerst Druckzeit oder Filament ein, sonst wären Preis und Kosten 0 €"));
    }
    if r.apply == "price" && price_lock(&st.db, order_id).0.is_some() {
        return Err(bad("Das eBay-Angebot läuft noch: übernimm nur die Kosten oder beende es zuerst"));
    }
    // the calculation counts single pieces, the position sets
    let pieces = item.pieces.max(1) as f64;
    let mut input = ItemInput {
        job_id: item.job_id,
        description: item.description.clone(),
        quantity: Some((calc.quantity as f64 / pieces).ceil()),
        unit_price: item.unit_price,
        cost: crate::orders::round2(result.cost_per_piece * pieces),
    };
    if r.apply == "price" {
        input.unit_price = crate::orders::round2(result.price_per_piece * pieces);
    } else {
        // only the cost: the quantity stays as well
        input.quantity = Some(item.quantity);
    }
    st.db.update_item(id, &input)?;
    calc.edited = true;
    let saved = st.db.save_item_calc(id, calc)?;
    Ok(Json(json!({ "calc": saved })))
}

/// Price of prints in an order (or a new one): `net` is their suggested price, the eBay fees come
/// on top. The fixed fee and the fee on the shipping count once per order. Orders without eBay
/// fees and those bought already keep `net`.
fn order_price(db: &Db, order_id: Option<i64>, net: f64) -> Result<f64, String> {
    let ebay = db.ebay_settings();
    let applies = match order_id {
        Some(o) => db.order_fees(o, &ebay).is_some_and(|f| f.source != "bestellung"),
        None => ebay.fee_all_orders,
    };
    if !applies {
        return Ok(crate::orders::round2(net));
    }
    let items = order_id.map(|o| db.items(o)).transpose()?.unwrap_or_default();
    let (shipping, goods): (Vec<_>, Vec<_>) = items.iter().partition(|i| crate::discounts::is_shipping(&i.description));
    let sum = |l: &[&crate::orders::Item]| l.iter().map(|i| i.total()).sum::<f64>();
    let ship = if shipping.is_empty() { db.cheapest_shipping() } else { sum(&shipping) };
    let (fees, goods) = (ebay.channel_fees(), sum(&goods));
    Ok(if goods > 0.0 { fees.add_up(net, goods + ship) } else { fees.gross_up(net, ship) })
}

/// Cost and suggested price of a print, without what went on stock.
fn print_cost(db: &Db, j: &Job, settings: &Settings) -> Result<(f64, f64), String> {
    let filament: f64 = db.usages(j.id)?.iter().map(|u| u.cost).sum();
    let c = cost_of(db, j, filament, settings);
    let share = 1.0 - db.split_off(j.id)?;
    Ok((c.total * share, c.suggested_price * share))
}

#[derive(Deserialize)]
struct PrintPrice {
    job_ids: Vec<i64>,
    #[serde(default)]
    order_id: Option<i64>,
}

/// What prints would cost the customer as positions of an order, nothing is stored.
async fn print_price(State(st): State<AppState>, Json(p): Json<PrintPrice>) -> ApiResult<Value> {
    let settings = st.db.settings();
    let (mut cost, mut net) = (0.0, 0.0);
    for j in crate::workflow::free_prints(&st.db, &p.job_ids)? {
        let (c, n) = print_cost(&st.db, &j, &settings)?;
        cost += c;
        net += n;
    }
    let price = order_price(&st.db, p.order_id, net)?;
    Ok(Json(json!({ "cost": cost, "price": price, "with_fees": price > crate::orders::round2(net) })))
}

/// Add a position; a print fills in description, price and costs.
fn add_item_to(db: &Db, order_id: i64, mut i: ItemInput) -> Result<i64, String> {
    if let Some(job_id) = i.job_id {
        let job = db.job(job_id)?.ok_or_else(|| "Druck nicht gefunden".to_string())?;
        let filament: f64 = db.usages(job.id)?.iter().map(|u| u.cost).sum();
        let cost = cost_of(db, &job, filament, &db.settings());
        if i.description.trim().is_empty() {
            i.description = format!("3D-Druck: {}", crate::workflow::part_name(&job.filename));
        }
        if i.unit_price <= 0.0 {
            let qty = i.quantity.filter(|q| *q > 0.0).unwrap_or(1.0);
            i.unit_price = crate::orders::round2(order_price(db, Some(order_id), cost.suggested_price * qty)? / qty);
        }
        i.cost = cost.total;
    } else if i.description.trim().is_empty() {
        return Err("Beschreibung fehlt".to_string());
    }
    db.add_item(order_id, &i)
}

#[derive(Deserialize)]
struct PrintsInput {
    job_ids: Vec<i64>,
    how: PrintsAs,
    /// Text of the position for "one".
    #[serde(default)]
    description: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum PrintsAs {
    /// Only linked, the positions stay as they are.
    Link,
    /// Each print is a position of its own.
    Items,
    /// Parts of one object: one position with the cost of all.
    One,
}

async fn add_prints(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<PrintsInput>) -> ApiResult<Value> {
    add_prints_to(&st.db, id, &p)?;
    Ok(Json(json!({ "ok": true })))
}

/// Puts several prints into one order.
fn add_prints_to(db: &Db, order_id: i64, p: &PrintsInput) -> Result<(), String> {
    db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    let jobs = crate::workflow::free_prints(db, &p.job_ids)?;
    if p.how != PrintsAs::Link && jobs.iter().any(|j| j.status == "running") {
        return Err("Ein Druck läuft noch, seine Kosten stehen erst am Ende fest. Ordne ihn nur zu.".into());
    }
    match p.how {
        PrintsAs::Link => crate::workflow::link_prints(db, &p.job_ids, order_id)?,
        PrintsAs::Items => {
            // one fee for all, each print carries its share of it
            let settings = db.settings();
            let nets = jobs.iter().map(|j| Ok(print_cost(db, j, &settings)?.1)).collect::<Result<Vec<f64>, String>>()?;
            let net: f64 = nets.iter().sum();
            let price = order_price(db, Some(order_id), net)?;
            let mut left = price;
            for (n, j) in jobs.iter().enumerate() {
                let own = if n + 1 == jobs.len() { left } else { price * nets[n] / net.max(f64::MIN_POSITIVE) };
                let unit_price = crate::orders::round2(own);
                left -= unit_price;
                add_item_to(db, order_id, ItemInput { job_id: Some(j.id), unit_price, ..ItemInput::default() })?;
            }
        }
        PrintsAs::One => {
            if p.description.trim().is_empty() {
                return Err("Beschreibung fehlt".into());
            }
            crate::workflow::link_prints(db, &p.job_ids, order_id)?;
            let settings = db.settings();
            let (mut cost, mut price) = (0.0, 0.0);
            for j in &jobs {
                let (c, n) = print_cost(db, j, &settings)?;
                cost += c;
                price += n;
            }
            let price = order_price(db, Some(order_id), price)?;
            let description = p.description.trim().to_string();
            db.add_item(order_id, &ItemInput { description, unit_price: price, cost, ..ItemInput::default() })?;
        }
    }
    Ok(())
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
        if r.job.private {
            return Err("Ein privater Druck gehört in keinen Auftrag".to_string().into());
        }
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
    #[serde(default)]
    variant_id: Option<i64>,
}

async fn add_product_item(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<ProductItem>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.add_product_item(id, p.product_id, p.quantity.unwrap_or(1.0), p.variant_id)? })))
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
    let ebay = st.db.ebay_products()?;
    let etsy = st.db.etsy_products()?;
    let settings = st.db.ebay_settings();
    let list = st.db.products()?;
    let materials = st.db.packaging()?;
    let ids: Vec<i64> = list.iter().map(|p| p.id).collect();
    let one = |p: crate::orders::Product| -> Result<Value, String> {
        let mut v = json!(p);
        let listing = ebay.iter().find(|e| e.product_id == p.id);
        v["ebay"] = json!(listing);
        v["etsy"] = json!(etsy.iter().find(|e| e.product_id == p.id));
        // estimated eBay fees per piece (on price + shipping), for the profit column
        let list = st.db.variants(p.id)?;
        let mut variants = json!(list);
        if settings.fee_all_orders || listing.is_some_and(|e| e.enabled || e.status == "aktiv") {
            let shipping = p.shipping_id.and_then(|id| st.db.shipping_method(id).ok().flatten()).map(|m| m.price).unwrap_or(0.0);
            v["ebay_fee"] = json!(settings.estimate_fee(p.price + shipping));
            for (x, v) in variants.as_array_mut().into_iter().flatten().zip(&list) {
                x["ebay_fee"] = json!(settings.estimate_fee(v.price_or(p.price) + shipping));
            }
        }
        v["images"] = json!(st.db.product_images(p.id)?);
        v["model"] = json!(st.db.product_model(p.id)?);
        v["variant_attrs"] = json!(st.db.variant_attrs(p.id));
        v["variants"] = variants;
        add_pack(&st.db, &mut v, &p, &materials)?;
        v["calc"] = json!(st.db.product_calc(p.id)?);
        Ok(v)
    };
    let products = st.db.many(&[(Of::Product, &ids)], || list.into_iter().map(one).collect::<Result<Vec<_>, _>>())?;
    let s = settings;
    let es = st.db.etsy_settings();
    Ok(Json(json!({ "products": products, "ebay_connected": s.connected(), "ebay_missing": s.missing(), "etsy_connected": es.connected(), "etsy_missing": es.missing() })))
}

/// `?later=true`: more changes of the same article follow. The last one brings eBay and Etsy up to
/// date with all of them, and should it never come, the next look at eBay does.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Push {
    later: bool,
}

impl Push {
    async fn send(&self, db: &Db, id: i64) -> Option<String> {
        if self.later {
            return db.ebay_waits(id).err();
        }
        sync_if_listed(db, id).await
    }
}

/// Pushes an article to eBay if it is (or was) listed there. Returns the error, if any:
/// saving the article itself has worked.
async fn sync_if_listed(db: &Db, id: i64) -> Option<String> {
    if let Err(e) = db.ebay_waits(id) {
        return Some(e);
    }
    // Etsy follows too; its error stays with the article (badge, retried every 10 minutes)
    if let Some(e) = crate::etsy_products::sync_if_listed(db, id).await {
        tracing::warn!("Etsy: Artikel {id}: {e}");
    }
    let e = db.ebay_product(id).ok().flatten()?;
    if !e.enabled && !matches!(e.status.as_str(), "aktiv" | "entwurf") {
        return None;
    }
    crate::ebay_products::sync(db, id).await.err()
}

async fn put_product_ebay(State(st): State<AppState>, Path(id): Path<i64>, Json(e): Json<crate::ebay_products::EbayProductInput>) -> ApiResult<Value> {
    st.db.set_ebay_product(id, &e)?;
    crate::shop_articles::settle(&st.db, id)?;
    let error = sync_if_listed(&st.db, id).await;
    // other names for the choice: with a new listing it works
    let refused = error.as_ref().is_some_and(|m| m.starts_with(crate::ebay_products::NAMES_REFUSED));
    Ok(Json(json!({ "ebay": st.db.ebay_product(id)?, "ebay_error": error, "names_refused": refused })))
}

async fn sync_product_ebay(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!(crate::ebay_products::sync(&st.db, id).await?)))
}

/// Puts the eBay draft of an article online.
async fn activate_product_ebay(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!(crate::ebay_products::activate(&st.db, id).await?)))
}

async fn refresh_product_ebay(State(st): State<AppState>) -> ApiResult<Value> {
    // the purchases first: they explain what is missing on eBay
    crate::ebay_orders::fetch(&st.db).await?;
    Ok(Json(json!({ "changed": crate::ebay_products::refresh_all(&st.db).await? })))
}

async fn upload_product_images(State(st): State<AppState>, Path(id): Path<i64>, Query(push): Query<Push>, mut mp: Multipart) -> ApiResult<Value> {
    let mut ids = Vec::new();
    while let Some(field) = mp.next_field().await.map_err(upload_error)? {
        let name = field.file_name().unwrap_or("bild.jpg").to_string();
        let ct = field.content_type().unwrap_or("").to_string();
        let bytes = field.bytes().await.map_err(upload_error)?;
        ids.push(st.db.add_product_image(id, &name, &ct, &bytes)?);
    }
    let error = push.send(&st.db, id).await;
    Ok(Json(json!({ "ids": ids, "ebay_error": error })))
}

#[derive(Deserialize)]
struct ImageOrder {
    ids: Vec<i64>,
}

fn png(data: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "private, max-age=300")], data).into_response()
}

/// First file of a multipart upload: (name, content type, bytes).
async fn first_file(mp: &mut Multipart) -> Result<(String, String, Vec<u8>), ApiError> {
    while let Some(field) = mp.next_field().await.map_err(upload_error)? {
        if let Some(name) = field.file_name().map(str::to_string) {
            let ct = field.content_type().unwrap_or("application/octet-stream").to_string();
            let bytes = field.bytes().await.map_err(upload_error)?;
            return Ok((name, ct, bytes.into()));
        }
    }
    Err(bad("Keine Datei hochgeladen"))
}

async fn upload_product_model(State(st): State<AppState>, Path(id): Path<i64>, Query(push): Query<Push>, mut mp: Multipart) -> ApiResult<Value> {
    let (name, ct, data) = first_file(&mut mp).await?;
    if !crate::preview::is_model(&name) {
        return Err(bad(format!("{name} ist kein 3D-Modell (STL, 3MF, OBJ, AMF)")));
    }
    let preview = render_async(name.clone(), data.clone()).await.map_err(|e| bad(format!("Aus {name} ließ sich keine Vorschau erstellen: {e}")))?;
    st.db.set_product_model(id, &name, &ct, &data, &preview)?;
    let error = if preview_in_listing(&st.db, id)? { push.send(&st.db, id).await } else { None };
    Ok(Json(json!({ "model": st.db.product_model(id)?, "ebay_error": error })))
}

/// The preview is one of the article's listing pictures: it has no photos, or it is chosen next to them.
fn preview_in_listing(db: &Db, id: i64) -> crate::db::DbResult<bool> {
    Ok(db.product_images(id)?.is_empty() || db.product_model(id)?.is_some_and(|m| m.with_photos))
}

#[derive(Deserialize)]
struct ModelOptions {
    with_photos: bool,
}

/// `{with_photos}`: the preview also goes to eBay and Etsy after the article's own photos.
async fn put_product_model(State(st): State<AppState>, Path(id): Path<i64>, Query(push): Query<Push>, Json(o): Json<ModelOptions>) -> ApiResult<Value> {
    st.db.set_product_model_with_photos(id, o.with_photos)?;
    let error = if st.db.product_images(id)?.is_empty() { None } else { push.send(&st.db, id).await };
    Ok(Json(json!({ "model": st.db.product_model(id)?, "ebay_error": error })))
}

#[derive(Deserialize)]
struct ForOrder {
    /// The file is printed for this order: its mark goes in front of the name.
    order: Option<i64>,
}

async fn get_product_model(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<ForOrder>) -> Result<Response, ApiError> {
    let (name, ct, data) = st.db.product_model_file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Kein 3D-Modell".into()))?;
    let name = q.order.map_or(name.clone(), |o| crate::workflow::tagged_name(o, &name));
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    Ok(([(header::CONTENT_TYPE, ct), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{ascii}\""))], data).into_response())
}

async fn get_product_model_preview(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let (data, _) = st.db.product_model_preview(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Kein 3D-Modell".into()))?;
    Ok(png(data))
}

// ---------- pictures with another background ----------

/// The 3D model without background: `png` as base64 with the model on top and its shadow below,
/// the size and the parts that can be colored.
async fn cutout(name: String, data: Vec<u8>, view: crate::preview::View) -> ApiResult<Value> {
    let c = crate::preview::cutout_async(name, data, view).await.map_err(bad)?;
    let png = base64::engine::general_purpose::STANDARD.encode(&c.png);
    Ok(Json(json!({ "png": png, "size_mm": c.size_mm, "parts": c.parts })))
}

async fn product_model_cutout(State(st): State<AppState>, Path(id): Path<i64>, Query(v): Query<crate::preview::View>) -> ApiResult<Value> {
    let (name, _, data) = st.db.product_model_file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Kein 3D-Modell".into()))?;
    cutout(name, data, v).await
}

async fn model_cutout(State(st): State<AppState>, Path(id): Path<i64>, Query(v): Query<crate::preview::View>) -> ApiResult<Value> {
    let (name, _, data) = st.db.model_file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Modell nicht gefunden".into()))?;
    cutout(name, data, v).await
}

async fn file_cutout(Query(v): Query<crate::preview::View>, mut mp: Multipart) -> ApiResult<Value> {
    let (name, _, data) = first_file(&mut mp).await?;
    if !crate::preview::is_model(&name) {
        return Err(bad(format!("{name} ist kein 3D-Modell (STL, 3MF, OBJ, AMF)")));
    }
    cutout(name, data, v).await
}

async fn picture_mask(body: axum::body::Bytes) -> Result<Response, ApiError> {
    Ok(png(crate::pictures::mask_async(body.to_vec()).await.map_err(bad)?))
}

async fn start_background(State(st): State<AppState>, Json(s): Json<crate::pictures::Scene>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": crate::pictures::start(&st.db, s).map_err(bad)? })))
}

async fn start_realistic(State(st): State<AppState>, Json(r): Json<crate::pictures::Realistic>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": crate::pictures::start_realistic(&st.db, r).map_err(bad)? })))
}

/// The picture, or 202 while it is still being made.
async fn get_background(Path(id): Path<String>) -> Result<Response, ApiError> {
    Ok(match crate::pictures::result(&id).map_err(bad)? {
        Some(d) => ([(header::CONTENT_TYPE, crate::ebay::picture_type(&d).unwrap_or("image/jpeg"))], d).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    })
}

async fn delete_product_model(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let listed = preview_in_listing(&st.db, id)?;
    st.db.delete_product_model(id)?;
    let error = if listed { sync_if_listed(&st.db, id).await } else { None };
    Ok(Json(json!({ "ok": true, "ebay_error": error })))
}

// ---------- model library ----------

/// Volume, surface and size of a model, what its price is estimated from.
async fn measure(name: String, data: Vec<u8>) -> ApiResult<crate::preview::Measure> {
    if !crate::preview::is_model(&name) {
        return Err(bad(format!("{name} ist kein 3D-Modell (STL, 3MF, OBJ, AMF)")));
    }
    Ok(Json(crate::preview::measure_async(name, data).await.map_err(bad)?))
}

async fn measure_file(mut mp: Multipart) -> ApiResult<crate::preview::Measure> {
    let (name, _, data) = first_file(&mut mp).await?;
    measure(name, data).await
}

async fn measure_model(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<crate::preview::Measure> {
    let (name, _, data) = st.db.model_file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Modell nicht gefunden".into()))?;
    measure(name, data).await
}

async fn measure_product_model(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<crate::preview::Measure> {
    let (name, _, data) = st.db.product_model_file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Kein 3D-Modell".into()))?;
    measure(name, data).await
}

async fn estimate_choices(State(st): State<AppState>) -> ApiResult<crate::model_estimate::Choices> {
    Ok(Json(crate::model_estimate::choices(&st.db)?))
}

/// Price of an article before it is sliced. Nothing is stored.
async fn estimate_model(State(st): State<AppState>, Json(r): Json<crate::model_estimate::Input>) -> ApiResult<crate::model_estimate::Answer> {
    Ok(Json(crate::model_estimate::estimate(&st.db, &r)?))
}

/// Renders the preview; an empty picture when the file can't be drawn (it is kept anyway).
async fn library_preview(name: &str, data: &[u8]) -> Vec<u8> {
    match render_async(name.to_string(), data.to_vec()).await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("Keine Vorschau für {name}: {e}");
            Vec::new()
        }
    }
}

async fn list_models(State(st): State<AppState>) -> ApiResult<Value> {
    let settings = st.db.settings();
    let products = st.db.model_products()?;
    // prints per model: count, filament, cost, last print
    let mut stats: BTreeMap<i64, (i64, f64, f64, String)> = BTreeMap::new();
    let links = st.db.job_models()?;
    if !links.is_empty() {
        let jobs: Vec<Job> = st.db.jobs(100_000)?.into_iter().filter(|j| links.contains_key(&j.id)).collect();
        for (j, (usages, cost)) in jobs.iter().zip(job_costs(&st.db, &jobs, &settings)?) {
            let e = stats.entry(links[&j.id]).or_insert((0, 0.0, 0.0, String::new()));
            e.0 += 1;
            e.1 += usages.iter().map(|u| u.grams).sum::<f64>();
            e.2 += cost.total;
            if j.started > e.3 {
                e.3 = j.started.clone();
            }
        }
    }
    let mut cats: Vec<String> = Vec::new();
    let models: Vec<Value> = st
        .db
        .models()?
        .into_iter()
        .map(|m| {
            if !m.category.is_empty() && !cats.contains(&m.category) {
                cats.push(m.category.clone());
            }
            let (prints, grams, cost, last) = stats.get(&m.id).cloned().unwrap_or_default();
            let mut v = json!(m);
            v["prints"] = json!(prints);
            v["avg_grams"] = json!(if prints > 0 { grams / prints as f64 } else { 0.0 });
            v["avg_cost"] = json!(if prints > 0 { cost / prints as f64 } else { 0.0 });
            v["last_print"] = json!(last);
            v["products"] = json!(products.get(&m.id).map(|l| l.iter().map(|(id, n)| json!({ "id": id, "name": n })).collect::<Vec<_>>()).unwrap_or_default());
            v
        })
        .collect();
    cats.sort_by_key(|c| c.to_lowercase());
    Ok(Json(json!({ "models": models, "categories": cats })))
}

/// Multipart: one or more files, optional fields name, category, note (name only with one file).
async fn upload_models(State(st): State<AppState>, mut mp: Multipart) -> ApiResult<Value> {
    let mut input = crate::library::ModelInput::default();
    let mut files: Vec<(String, String, Vec<u8>)> = Vec::new();
    while let Some(field) = mp.next_field().await.map_err(upload_error)? {
        match field.file_name().map(str::to_string) {
            Some(name) => {
                let ct = field.content_type().unwrap_or("application/octet-stream").to_string();
                let bytes = field.bytes().await.map_err(upload_error)?;
                crate::library::check_file(&name).map_err(bad)?;
                files.push((name, ct, bytes.into()));
            }
            None => {
                let key = field.name().unwrap_or("").to_string();
                let text = field.text().await.map_err(upload_error)?;
                match key.as_str() {
                    "name" => input.name = text,
                    "category" => input.category = text,
                    "note" => input.note = text,
                    _ => {}
                }
            }
        }
    }
    if files.is_empty() {
        return Err(bad("Keine Datei hochgeladen"));
    }
    if files.len() > 1 {
        input.name.clear();
    }
    let mut ids = Vec::new();
    let mut no_preview = Vec::new();
    for (name, ct, data) in files {
        let preview = library_preview(&name, &data).await;
        if preview.is_empty() {
            no_preview.push(name.clone());
        }
        ids.push(st.db.add_model(&input, &name, &ct, &data, &preview)?);
    }
    Ok(Json(json!({ "ids": ids, "no_preview": no_preview })))
}

async fn update_model(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<crate::library::ModelInput>) -> ApiResult<Value> {
    st.db.update_model(id, &m)?;
    Ok(Json(json!({ "model": st.db.model(id)? })))
}

async fn delete_model(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_model(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_model_file(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<ForOrder>) -> Result<Response, ApiError> {
    let (name, ct, data) = st.db.model_file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Modell nicht gefunden".into()))?;
    let name = q.order.map_or(name.clone(), |o| crate::workflow::tagged_name(o, &name));
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    Ok(([(header::CONTENT_TYPE, ct), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{ascii}\""))], data).into_response())
}

async fn replace_model_file(State(st): State<AppState>, Path(id): Path<i64>, mut mp: Multipart) -> ApiResult<Value> {
    let (name, ct, data) = first_file(&mut mp).await?;
    crate::library::check_file(&name).map_err(bad)?;
    let preview = library_preview(&name, &data).await;
    let products = st.db.replace_model_file(id, &name, &ct, &data, &preview)?;
    // articles without own pictures show the new preview on eBay too
    let mut error = None;
    for p in products {
        if preview_in_listing(&st.db, p)? {
            if let Some(e) = sync_if_listed(&st.db, p).await {
                error.get_or_insert(e);
            }
        }
    }
    Ok(Json(json!({ "model": st.db.model(id)?, "no_preview": preview.is_empty(), "ebay_error": error })))
}

async fn get_model_preview(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let data = st.db.model_preview(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Keine Vorschau".into()))?;
    Ok(png(data))
}

#[derive(Deserialize)]
struct OrderRef {
    order_id: i64,
}

async fn model_to_order(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<OrderRef>) -> ApiResult<Value> {
    Ok(Json(json!({ "file_id": st.db.add_model_to_order(id, r.order_id)? })))
}

#[derive(Deserialize)]
struct JobModel {
    model_id: Option<i64>,
}

async fn put_job_model(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<JobModel>) -> ApiResult<Value> {
    st.db.set_job_model(id, r.model_id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ModelRef {
    model_id: i64,
}

async fn product_model_from_library(State(st): State<AppState>, Path(id): Path<i64>, Query(push): Query<Push>, Json(r): Json<ModelRef>) -> ApiResult<Value> {
    st.db.set_product_model_from_library(id, r.model_id)?;
    let error = if preview_in_listing(&st.db, id)? { push.send(&st.db, id).await } else { None };
    Ok(Json(json!({ "model": st.db.product_model(id)?, "ebay_error": error })))
}

/// Puts the article's own model into the library (and links the article to it).
async fn product_model_to_library(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    if let Some(m) = st.db.product_model_library(id)? {
        return Ok(Json(json!({ "id": m, "existed": true })));
    }
    let (name, ct, data) = st.db.product_model_file(id)?.ok_or_else(|| bad("Der Artikel hat kein 3D-Modell"))?;
    let (preview, _) = st.db.product_model_preview(id)?.unwrap_or_default();
    let pname = st.db.products()?.into_iter().find(|p| p.id == id).map(|p| p.name).unwrap_or_default();
    let mid = st.db.add_model(&crate::library::ModelInput { name: pname, ..Default::default() }, &name, &ct, &data, &preview)?;
    st.db.set_product_model_from_library(id, mid)?;
    Ok(Json(json!({ "id": mid })))
}

/// Puts an order file (e.g. from a shop request) into the library.
async fn file_to_library(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let (f, data) = st.db.file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Datei nicht gefunden".into()))?;
    crate::library::check_file(&f.name).map_err(bad)?;
    let preview = library_preview(&f.name, &data).await;
    let note = format!("aus Auftrag {}", crate::orders::order_number(f.order_id));
    let mid = st.db.add_model(&crate::library::ModelInput { note, ..Default::default() }, &f.name, &f.content_type, &data, &preview)?;
    Ok(Json(json!({ "id": mid })))
}

/// Preview of an order file that is a 3D model.
async fn file_preview(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let (f, data) = st.db.file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Datei nicht gefunden".into()))?;
    if !crate::preview::is_model(&f.name) {
        return Err(bad(format!("{} ist kein 3D-Modell", f.name)));
    }
    Ok(png(render_async(f.name, data).await.map_err(bad)?))
}

/// Shop: preview picture of an uploaded model (e.g. for the print service form).
async fn shop_preview(mut mp: Multipart) -> Result<Response, ApiError> {
    let (name, _, data) = first_file(&mut mp).await?;
    if !crate::preview::is_model(&name) {
        return Err(bad(format!("{name} ist kein 3D-Modell (STL, 3MF, OBJ, AMF)")));
    }
    Ok(png(render_async(name, data).await.map_err(bad)?))
}

async fn order_product_images(State(st): State<AppState>, Path(id): Path<i64>, Query(push): Query<Push>, Json(o): Json<ImageOrder>) -> ApiResult<Value> {
    st.db.set_image_order(id, &o.ids)?;
    let error = push.send(&st.db, id).await;
    Ok(Json(json!({ "ok": true, "ebay_error": error })))
}

async fn get_product_image(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let (_, data, _) = st.db.product_image(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Bild nicht gefunden".into()))?;
    // by content: the type sent along with an older upload may be anything
    let ct = crate::ebay::picture_type(&data).unwrap_or("application/octet-stream");
    // another picture gets another number
    Ok(([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "private, max-age=31536000, immutable")], data).into_response())
}

/// A picture for the description of an article, which refers to it as `![](bild:{id})`.
async fn upload_text_image(State(st): State<AppState>, mut mp: Multipart) -> ApiResult<Value> {
    let (_, _, data) = first_file(&mut mp).await?;
    Ok(Json(json!({ "id": st.db.add_text_image(&data)? })))
}

async fn get_text_image(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let data = st.db.text_image(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Bild nicht gefunden".into()))?;
    let ct = crate::ebay::picture_type(&data).unwrap_or("application/octet-stream");
    Ok(([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "private, max-age=31536000, immutable")], data).into_response())
}

#[derive(Deserialize)]
struct DescriptionPreview {
    text: String,
    #[serde(default)]
    title: String,
}

/// The description as eBay shows it, with pictures and logo from Layra.
async fn preview_description(State(st): State<AppState>, Json(d): Json<DescriptionPreview>) -> ApiResult<Value> {
    let s = st.db.ebay_settings();
    let logo = if s.look_logo && st.db.logo().is_some() { "/api/company/logo".into() } else { String::new() };
    let look = crate::description::Look { color: s.look_color, logo, name: st.db.company().name, about: s.about };
    Ok(Json(json!({ "html": crate::description::page(&st.db, &d.text, &d.title, &look, &|id| Some(format!("/api/text-images/{id}"))) })))
}

async fn delete_product_image(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let error = match st.db.delete_product_image(id)? {
        Some(pid) => sync_if_listed(&st.db, pid).await,
        None => None,
    };
    Ok(Json(json!({ "ok": true, "ebay_error": error })))
}

async fn list_filament_types(State(st): State<AppState>) -> ApiResult<Vec<FilamentType>> {
    Ok(Json(st.db.filament_types()?))
}

async fn create_filament_type(State(st): State<AppState>, Json(t): Json<FilamentTypeInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_filament_type(&t)? })))
}

async fn update_filament_type(State(st): State<AppState>, Path(id): Path<i64>, Json(t): Json<FilamentTypeInput>) -> ApiResult<Value> {
    st.db.update_filament_type(id, &t)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_filament_type(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_filament_type(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_shop_colors(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "colors": st.db.shop_color_stock()?, "suggestions": st.db.shop_color_suggestions()? })))
}

async fn create_shop_color(State(st): State<AppState>, Json(c): Json<ShopColorInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_shop_color(&c)? })))
}

async fn update_shop_color(State(st): State<AppState>, Path(id): Path<i64>, Json(c): Json<ShopColorInput>) -> ApiResult<Value> {
    st.db.update_shop_color(id, &c)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_shop_color(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_shop_color(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_dryers(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({
        "dryers": st.db.dryers()?,
        "summary": st.db.dryer_summary()?,
        "spools_dried": st.db.spools_dried()?,
        "default_w": crate::dryers::DEFAULT_DRYER_W,
    })))
}

#[derive(Deserialize)]
struct RunQuery {
    dryer: Option<i64>,
    limit: Option<i64>,
}

async fn list_dryer_runs(State(st): State<AppState>, Query(q): Query<RunQuery>) -> ApiResult<Value> {
    Ok(Json(json!({ "runs": st.db.dryer_runs(q.dryer, q.limit.unwrap_or(200).clamp(1, 10_000))? })))
}

async fn create_dryer(State(st): State<AppState>, Json(d): Json<crate::dryers::DryerInput>) -> ApiResult<Value> {
    let id = st.db.create_dryer(&d)?;
    st.meters_changed.notify_one();
    Ok(Json(json!({ "id": id })))
}

async fn update_dryer(State(st): State<AppState>, Path(id): Path<i64>, Json(d): Json<crate::dryers::DryerInput>) -> ApiResult<Value> {
    st.db.update_dryer(id, &d)?;
    st.meters_changed.notify_one();
    Ok(Json(json!({ "ok": true })))
}

async fn delete_dryer(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_dryer(id)?;
    st.meters_changed.notify_one();
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DryerOrder {
    ids: Vec<i64>,
}

async fn order_dryers(State(st): State<AppState>, Json(o): Json<DryerOrder>) -> ApiResult<Value> {
    st.db.set_dryer_order(&o.ids)?;
    Ok(Json(json!({ "ok": true })))
}

async fn start_dryer(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<crate::dryers::RunInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.start_dryer_run(id, &r)? })))
}

async fn stop_dryer(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.stop_dryer(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn update_dryer_run(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<crate::dryers::RunInput>) -> ApiResult<Value> {
    st.db.update_dryer_run(id, &r)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_dryer_run(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_dryer_run(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn create_product(State(st): State<AppState>, Json(p): Json<ProductInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_product(&p)? })))
}

async fn update_product(State(st): State<AppState>, Path(id): Path<i64>, Query(push): Query<Push>, Json(p): Json<ProductInput>) -> ApiResult<Value> {
    st.db.update_product(id, &p)?;
    crate::shop_articles::settle(&st.db, id)?;
    // price, text or archiving go to eBay right away
    let error = push.send(&st.db, id).await;
    let etsy_error = st.db.etsy_product(id)?.map(|e| e.error).filter(|e| !e.is_empty());
    Ok(Json(json!({ "ok": true, "ebay_error": error, "etsy_error": etsy_error })))
}

#[derive(Deserialize)]
struct Favorite {
    favorite: bool,
}

async fn put_product_favorite(State(st): State<AppState>, Path(id): Path<i64>, Json(f): Json<Favorite>) -> ApiResult<Value> {
    st.db.set_product_favorite(id, f.favorite)?;
    Ok(Json(json!({ "ok": true })))
}

async fn put_product_etsy(State(st): State<AppState>, Path(id): Path<i64>, Json(e): Json<crate::etsy_products::EtsyProductInput>) -> ApiResult<Value> {
    st.db.set_etsy_product(id, &e)?;
    let error = crate::etsy_products::sync_if_listed(&st.db, id).await;
    Ok(Json(json!({ "etsy": st.db.etsy_product(id)?, "etsy_error": error })))
}

async fn sync_product_etsy(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!(crate::etsy_products::sync(&st.db, id).await?)))
}

#[derive(Deserialize)]
struct StockChange {
    /// Pieces to add (negative: take out).
    #[serde(default)]
    delta: i64,
    /// "druck", "auftrag" or "manuell" (default).
    #[serde(default)]
    reason: String,
    #[serde(default)]
    note: String,
    job_id: Option<i64>,
    /// Several prints that together make the object (e.g. body and base).
    #[serde(default)]
    job_ids: Vec<i64>,
    order_id: Option<i64>,
    /// Required for an article with variants.
    variant_id: Option<i64>,
    /// What each piece is packed in, None: as set for the article.
    packaging: Option<Vec<crate::packaging::UsedInput>>,
    /// Set it for the article as well.
    #[serde(default)]
    remember: bool,
    /// The packaging of pieces taken out stays here.
    #[serde(default)]
    packaging_back: bool,
}

#[derive(Deserialize)]
struct InventoryQuery {
    product: Option<i64>,
}

/// Finished prints on stock with their value, plus the latest changes.
async fn inventory(State(st): State<AppState>, Query(q): Query<InventoryQuery>) -> ApiResult<Value> {
    let ebay = st.db.ebay_products()?;
    let etsy = st.db.etsy_products()?;
    let products = st.db.products()?;
    let materials = st.db.packaging()?;
    let ids: Vec<i64> = products.iter().map(|p| p.id).collect();
    let one = |p: &crate::orders::Product| -> Result<Value, String> {
        let mut v = json!(p);
        v["variant_attrs"] = json!(st.db.variant_attrs(p.id));
        v["variants"] = json!(st.db.variants(p.id)?);
        add_pack(&st.db, &mut v, p, &materials)?;
        v["ebay"] = json!(ebay.iter().find(|e| e.product_id == p.id));
        v["etsy"] = json!(etsy.iter().find(|e| e.product_id == p.id));
        v["images"] = json!(st.db.product_images(p.id)?);
        v["model"] = json!(st.db.product_model(p.id)?);
        Ok(v)
    };
    let ((pieces, cost, value), items) = st.db.many(&[(Of::Product, &ids)], || {
        Ok::<_, String>((st.db.parts_on_stock()?, products.iter().map(one).collect::<Result<Vec<_>, _>>()?))
    })?;
    Ok(Json(json!({
        "items": items,
        "pieces": pieces,
        "cost": cost,
        "value": value,
        "moves": st.db.stock_moves(q.product, if q.product.is_some() { 500 } else { 100 })?,
    })))
}

/// Books finished pieces into (or out of) stock; eBay follows.
async fn adjust_stock(State(st): State<AppState>, Path(id): Path<i64>, Json(c): Json<StockChange>) -> ApiResult<Value> {
    let reason = match c.reason.as_str() {
        "druck" | "auftrag" => c.reason.as_str(),
        _ => "manuell",
    };
    let job_id = c.job_id.or(c.job_ids.first().copied());
    for j in c.job_ids.iter().chain(&job_id).filter(|_| reason == "druck") {
        if st.db.job(*j)?.is_some_and(|j| j.private) {
            return Err(crate::workflow::PRIVATE.to_string().into());
        }
    }
    st.db.no_set(c.variant_id)?;
    let m = crate::inventory::Move { reason, note: &c.note, job_id, order_id: c.order_id, more_jobs: &c.job_ids, packaging: c.packaging.as_deref(), packaging_back: c.packaging_back };
    let (stock, orders) = st.db.atomic(|| {
        // a print of the article shows what it takes
        if let Some(job) = job_id.filter(|_| reason == "druck" && c.job_ids.len() < 2).map(|j| st.db.job(j)).transpose()?.flatten() {
            crate::article_prints::learn(&st.db, (id, c.variant_id), &job)?;
        }
        if let Some(items) = c.packaging.clone().filter(|_| c.remember) {
            st.db.set_ware_packaging(id, &crate::piece_packaging::PackInput { variant_id: c.variant_id, items, stock: false })?;
        }
        let stock = match c.variant_id {
            Some(vid) => {
                if st.db.variant(vid)?.map(|v| v.product_id) != Some(id) {
                    return Err("Variante nicht gefunden".to_string());
                }
                st.db.adjust_variant_stock(vid, c.delta, &m)?
            }
            None if st.db.has_variants(id) => return Err("Wähle die Variante, deren Bestand sich ändert".to_string()),
            None => st.db.adjust_product_stock(id, c.delta, &m)?,
        };
        if reason != "druck" || c.delta <= 0 {
            return Ok((stock, Vec::new()));
        }
        let orders = crate::workflow::serve_waiting(&st.db, id, c.variant_id)?;
        let stock = match c.variant_id {
            Some(v) => st.db.variant(v)?.map_or(0, |v| v.stock),
            None => st.db.product(id)?.map_or(0, |p| p.stock),
        };
        Ok((stock, orders))
    })?;
    let error = sync_if_listed(&st.db, id).await;
    let orders: Vec<String> = orders.into_iter().map(crate::orders::order_number).collect();
    Ok(Json(json!({ "stock": stock, "orders": orders, "ebay": st.db.ebay_product(id)?, "ebay_error": error })))
}

async fn put_product_packaging(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<crate::piece_packaging::PackInput>) -> ApiResult<Value> {
    st.db.set_ware_packaging(id, &p)?;
    Ok(Json(json!({ "ok": true })))
}

/// Adds to an article and its variants what a piece is packed in.
fn add_pack(db: &Db, v: &mut Value, p: &crate::orders::Product, materials: &[crate::packaging::Material]) -> Result<(), String> {
    v["pack"] = json!(db.pack_info((p.id, None), p.stock, materials)?);
    for x in v["variants"].as_array_mut().into_iter().flatten() {
        x["pack"] = json!(db.pack_info((p.id, x["id"].as_i64()), x["stock"].as_i64().unwrap_or(0), materials)?);
    }
    Ok(())
}

/// Saves the variants of an article. eBay follows when the article itself is saved.
async fn put_product_variants(State(st): State<AppState>, Path(id): Path<i64>, Json(v): Json<crate::variants::VariantsInput>) -> ApiResult<Value> {
    let variants = st.db.set_variants(id, &v)?;
    st.db.ebay_waits(id)?;
    Ok(Json(json!({ "variants": variants })))
}

async fn delete_product(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    if let Some(e) = st.db.etsy_product(id)? {
        if e.status == "aktiv" {
            st.db.set_etsy_product(id, &crate::etsy_products::EtsyProductInput { enabled: false, ..Default::default() })?;
            crate::etsy_products::sync(&st.db, id)
                .await
                .map_err(|err| format!("Das Etsy-Angebot ließ sich nicht deaktivieren, der Artikel bleibt: {err}"))?;
        }
    }
    if let Some(e) = st.db.ebay_product(id)? {
        if matches!(e.status.as_str(), "aktiv" | "entwurf") {
            st.db.set_ebay_product(id, &crate::ebay_products::EbayProductInput { enabled: false, ..Default::default() })?;
            crate::ebay_products::sync(&st.db, id)
                .await
                .map_err(|err| format!("Das eBay-Angebot ließ sich nicht beenden, der Artikel bleibt: {err}"))?;
        }
    }
    st.db.atomic(|| {
        st.db.delete_etsy_product(id)?;
        st.db.delete_ebay_product(id)?;
        st.db.delete_product(id)
    })?;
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

async fn delivery_note_pdf(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let n = st.db.delivery_note(id)?;
    let pdf = crate::invoice::render_doc(&n, &st.db.company(), st.db.logo().as_deref(), crate::invoice::Kind::DeliveryNote)?;
    Ok(pdf_response(pdf, &format!("Lieferschein-{}", n.number)))
}

/// What goes into the parcel as one PDF: the delivery note and, once there are some, the invoice
/// and the letter.
async fn order_papers(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    use crate::invoice::Kind;
    let (note, invoice) = (st.db.delivery_note(id)?, st.db.order_invoice(id)?);
    let letter = crate::letter::for_print(&st.db, id)?;
    let docs: Vec<_> = std::iter::once((&note, Kind::DeliveryNote)).chain(invoice.as_ref().map(|i| (i, Kind::Invoice))).collect();
    let pdf = crate::invoice::render_docs(&docs, letter.as_ref(), &st.db.company(), st.db.logo().as_deref())?;
    let name = if invoice.is_some() { "Lieferschein-Rechnung" } else { "Lieferschein" };
    Ok(pdf_response(pdf, &format!("{name}-{}", note.number)))
}

async fn get_letter(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<crate::letter::View> {
    Ok(Json(crate::letter::view(&st.db, id)?))
}

async fn put_letter(State(st): State<AppState>, Path(id): Path<i64>, Json(l): Json<crate::letter::Input>) -> ApiResult<Value> {
    st.db.save_letter(id, &l.text)?;
    Ok(Json(json!({ "ok": true })))
}

/// The AI writes the letter, saved is it with PUT.
async fn write_letter(State(st): State<AppState>, Path(id): Path<i64>, Json(l): Json<crate::letter::Input>) -> ApiResult<Value> {
    Ok(Json(json!({ "text": crate::letter::generate(&st.db, id, &l.hint).await.map_err(bad)? })))
}

#[derive(Deserialize)]
struct ExportQuery {
    year: Option<i32>,
}

/// Invoices as CSV (semicolon, decimal comma, UTF-8 with BOM) for Excel and the tax office.
async fn export_invoices(State(st): State<AppState>, Query(q): Query<ExportQuery>) -> Result<Response, ApiError> {
    let mut invoices = st.db.invoices()?;
    invoices.retain(|i| q.year.is_none_or(|y| i.date.starts_with(&y.to_string())));
    let out = crate::invoice::csv(&invoices);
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

// ---------- shipping methods ----------

async fn list_shipping(State(st): State<AppState>) -> ApiResult<Value> {
    let products = st.db.products()?;
    let mut methods = Vec::new();
    for m in st.db.shipping_methods()? {
        let mut v = json!(m);
        v["articles"] = json!(products.iter().filter(|p| p.shipping_id == Some(m.id)).count());
        methods.push(v);
    }
    let s = st.db.ebay_settings();
    Ok(Json(json!({ "methods": methods, "ebay_connected": s.connected(), "default_policy": s.fulfillment_policy, "postage": crate::parcel::DHL })))
}

async fn shipping_ebay_check(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::policies::check(&st.db).await?))
}

async fn shipping_ebay_apply(State(st): State<AppState>, Json(d): Json<crate::policies::Decisions>) -> ApiResult<Value> {
    Ok(Json(json!({ "errors": crate::policies::apply(&st.db, &d).await? })))
}

async fn change_ebay_policy(State(st): State<AppState>, Path((kind, id)): Path<(String, String)>, Json(c): Json<crate::policies::Change>) -> ApiResult<Value> {
    crate::policies::change(&st.db, &kind, &id, &c).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn shipping_services(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::shipping::services(&st.db).await))
}

/// After saving a method: bring its eBay policy in line, and move listed articles to a new
/// policy id. An eBay error does not undo the save.
async fn sync_shipping(db: &Db, id: i64, before: &str) -> Option<String> {
    if !db.ebay_settings().connected() {
        return None;
    }
    let m = db.shipping_method(id).ok().flatten()?;
    if m.archived || (m.ebay_auto && m.service.trim().is_empty()) {
        return None;
    }
    if !m.ebay_auto && !m.ebay_policy.is_empty() {
        if let Err(e) = crate::policies::follow(db, id).await {
            return Some(e);
        }
    }
    match crate::shipping::ebay_policy(db, id).await {
        Err(e) => Some(e),
        Ok(policy) if policy != before => {
            for pid in db.shipping_users(id).unwrap_or_default() {
                if let Some(e) = sync_if_listed(db, pid).await {
                    return Some(e);
                }
            }
            undecided(db, id)
        }
        Ok(_) => undecided(db, id),
    }
}

/// What the owner still has to decide about a method.
fn undecided(db: &Db, id: i64) -> Option<String> {
    db.shipping_method(id).ok().flatten().map(|m| m.ebay_error).filter(|e| !e.is_empty())
}

async fn create_shipping(State(st): State<AppState>, Json(m): Json<crate::shipping::ShippingInput>) -> ApiResult<Value> {
    let id = st.db.create_shipping_method(&m)?;
    Ok(Json(json!({ "id": id, "ebay_error": sync_shipping(&st.db, id, "").await })))
}

async fn update_shipping(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<crate::shipping::ShippingInput>) -> ApiResult<Value> {
    let before = st.db.shipping_method(id)?.map(|m| m.ebay_policy).unwrap_or_default();
    st.db.update_shipping_method(id, &m)?;
    Ok(Json(json!({ "ok": true, "ebay_error": sync_shipping(&st.db, id, &before).await })))
}

async fn delete_shipping(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let Some(m) = st.db.shipping_method(id)? else { return Ok(Json(json!({ "ok": true }))) };
    if !st.db.shipping_users(id)?.is_empty() {
        st.db.delete_shipping_method(id)?; // refuses with the reason
    }
    let warning = crate::shipping::remove_policy(&st.db, &m).await.err();
    st.db.delete_shipping_method(id)?;
    Ok(Json(json!({ "ok": true, "ebay_error": warning })))
}

#[derive(Deserialize)]
struct IdOrder {
    ids: Vec<i64>,
}

async fn order_shipping(State(st): State<AppState>, Json(o): Json<IdOrder>) -> ApiResult<Value> {
    st.db.set_shipping_order(&o.ids)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ShippingPick {
    shipping_id: i64,
}

async fn add_order_shipping(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<ShippingPick>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.set_order_shipping_item(id, p.shipping_id)? })))
}

// ---------- discount codes ----------

async fn list_discount_codes(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "codes": st.db.discount_codes()?, "ebay_ready": st.db.ebay_settings().connected() })))
}

/// After saving a code: bring its eBay coupon in line; an eBay error does not undo the save.
async fn sync_coupon(db: &Db, id: i64) -> Option<String> {
    let d = db.discount_code_by_id(id).ok().flatten()?;
    if !d.ebay && d.ebay_promotion_id.is_empty() {
        return None;
    }
    crate::ebay_coupons::sync(db, id).await.err()
}

async fn create_discount_code(State(st): State<AppState>, Json(d): Json<crate::discounts::DiscountInput>) -> ApiResult<Value> {
    let id = st.db.create_discount_code(&d)?;
    Ok(Json(json!({ "id": id, "ebay_error": sync_coupon(&st.db, id).await })))
}

async fn update_discount_code(State(st): State<AppState>, Path(id): Path<i64>, Json(d): Json<crate::discounts::DiscountInput>) -> ApiResult<Value> {
    st.db.update_discount_code(id, &d)?;
    Ok(Json(json!({ "ok": true, "ebay_error": sync_coupon(&st.db, id).await })))
}

async fn delete_discount_code(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    if let Some(d) = st.db.discount_code_by_id(id)? {
        crate::ebay_coupons::remove(&st.db, &d)
            .await
            .map_err(|e| format!("Der Gutschein ließ sich bei eBay nicht entfernen, der Code bleibt deshalb bestehen: {e}"))?;
    }
    st.db.delete_discount_code(id)?;
    Ok(Json(json!({ "ok": true })))
}

/// Check all eBay coupons now (button on the discount code page).
async fn sync_discount_codes(State(st): State<AppState>) -> ApiResult<Value> {
    let errors = crate::ebay_coupons::sync_all(&st.db).await?;
    Ok(Json(json!({ "ok": true, "errors": errors })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CodeBody {
    code: String,
}

/// Use a discount code in an order; an empty code removes it.
async fn put_order_discount(State(st): State<AppState>, Path(id): Path<i64>, Json(b): Json<CodeBody>) -> ApiResult<Value> {
    let d = st.db.apply_discount(id, &b.code).map_err(bad)?;
    Ok(Json(json!({ "ok": true, "code": d })))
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
    Ok(Json(json!({ "id": crate::quotes::write_invoice(&st.db, id, &i)? })))
}

/// The customer takes the order without buying it on eBay.
async fn sell_direct(State(st): State<AppState>, Path(id): Path<i64>, Json(s): Json<crate::quotes::DirectSale>) -> ApiResult<Value> {
    Ok(Json(json!({ "invoice": crate::quotes::sell_direct(&st.db, id, &s).await? })))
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
    if let Some(o) = st.db.invoice(id)?.and_then(|i| i.order_id) {
        crate::customer_mails::update(&st.db, o, When::Soon);
    }
    Ok(Json(json!({ "ok": true })))
}

async fn invoice_pdf(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let inv = st.db.invoice(id)?.ok_or_else(|| "Rechnung nicht gefunden".to_string())?;
    let pdf = crate::invoice::render(&inv, &st.db.company(), st.db.logo().as_deref())?;
    Ok(pdf_response(pdf, &format!("Rechnung-{}", inv.number)))
}

// ---------- backups ----------

async fn get_backup_settings(State(st): State<AppState>) -> ApiResult<Value> {
    let mut s = st.db.backup_settings();
    let has_password = !s.webdav_password.is_empty();
    s.webdav_password.clear();
    let dir = crate::backup::dir(&s).display().to_string();
    let files = crate::backup::list(&s);
    Ok(Json(json!({ "settings": s, "has_password": has_password, "dir": dir, "state": st.db.backup_state(), "files": files })))
}

/// Checks and completes the form: an empty password keeps the stored one, "-" deletes it.
fn backup_input(db: &Db, mut s: crate::backup::BackupSettings) -> Result<crate::backup::BackupSettings, String> {
    s.dir = s.dir.trim().to_string();
    s.webdav_url = s.webdav_url.trim().to_string();
    s.webdav_user = s.webdav_user.trim().to_string();
    match s.webdav_password.as_str() {
        "" => s.webdav_password = db.backup_settings().webdav_password,
        "-" => s.webdav_password.clear(),
        _ => {}
    }
    if !(1..=168).contains(&s.interval_hours) {
        return Err("Abstand zwischen zwei Backups: 1 bis 168 Stunden".into());
    }
    if s.keep < 1 {
        return Err("Mindestens 1 Backup behalten".into());
    }
    if !s.webdav_url.is_empty() && !(s.webdav_url.starts_with("https://") || s.webdav_url.starts_with("http://")) {
        return Err("Die WebDAV-Adresse muss mit https:// beginnen".into());
    }
    if !s.dir.is_empty() && !std::path::Path::new(&s.dir).is_absolute() {
        return Err("Bitte den Backup-Ordner als vollständigen Pfad angeben, z. B. /mnt/nas/layra".into());
    }
    let d = crate::backup::dir(&s);
    std::fs::create_dir_all(&d).map_err(|e| {
        let hint = if cfg!(unix) && matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem) {
            " Der Dienst darf nur in /var/lib/layra schreiben. Für einen anderen Ordner: sudo systemctl edit layra, dort [Service] und ReadWritePaths=<Ordner> eintragen und Layra neu starten."
        } else {
            ""
        };
        format!("Ordner {} lässt sich nicht anlegen: {e}.{hint}", d.display())
    })?;
    Ok(s)
}

/// Backups hold everything, and the stored password is sent along: a new address needs the password.
fn new_webdav(db: &Db, who: &Caller, s: &crate::backup::BackupSettings) -> Result<(), ApiError> {
    if s.webdav_url.is_empty() || s.webdav_url == db.backup_settings().webdav_url {
        return Ok(());
    }
    confirmed(who)
}

async fn put_backup_settings(
    State(st): State<AppState>,
    axum::Extension(who): axum::Extension<Caller>,
    Json(s): Json<crate::backup::BackupSettings>,
) -> ApiResult<Value> {
    let s = backup_input(&st.db, s)?;
    new_webdav(&st.db, &who, &s)?;
    st.db.save_backup_settings(&s)?;
    Ok(Json(json!({ "ok": true })))
}

async fn backup_webdav_test(
    State(st): State<AppState>,
    axum::Extension(who): axum::Extension<Caller>,
    Json(s): Json<crate::backup::BackupSettings>,
) -> ApiResult<Value> {
    let s = backup_input(&st.db, s)?;
    new_webdav(&st.db, &who, &s)?;
    crate::backup::test_webdav(&s).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn create_backup(State(st): State<AppState>) -> ApiResult<Value> {
    let f = crate::backup::run(st.db.clone(), "manuell").await?;
    Ok(Json(json!({ "ok": true, "file": f, "state": st.db.backup_state() })))
}

fn backup_path(db: &Db, name: &str) -> Result<std::path::PathBuf, ApiError> {
    let p = crate::backup::dir(&db.backup_settings()).join(name);
    if !crate::backup::valid_name(name) || !p.is_file() {
        return Err(ApiError(StatusCode::NOT_FOUND, "Backup nicht gefunden".into()));
    }
    Ok(p)
}

async fn download_backup(State(st): State<AppState>, _: Confirmed, Path(name): Path<String>) -> Result<Response, ApiError> {
    let file = crate::file_body::FileBody::open(&backup_path(&st.db, &name)?).map_err(|e| e.to_string())?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
        ],
        axum::body::Body::new(file),
    )
        .into_response())
}

async fn delete_backup(State(st): State<AppState>, _: Confirmed, Path(name): Path<String>) -> ApiResult<Value> {
    let p = backup_path(&st.db, &name)?;
    std::fs::remove_file(p).map_err(|e| e.to_string())?;
    Ok(Json(json!({ "ok": true })))
}

/// Only for a `Person`: the backup brings its own users along.
async fn restore_backup_file(State(st): State<AppState>, _: Person, _: Confirmed, Path(name): Path<String>) -> ApiResult<Value> {
    let zip = std::fs::File::open(backup_path(&st.db, &name)?).map_err(|e| e.to_string())?;
    let safety = crate::backup::restore(st.db.clone(), zip).await?;
    Ok(Json(json!({ "ok": true, "safety": safety })))
}

async fn restore_backup_upload(State(st): State<AppState>, _: Person, _: Confirmed, req: Request) -> ApiResult<Value> {
    let zip = crate::backup::receive(&st.db, axum::RequestExt::into_limited_body(req)).await?;
    let safety = crate::backup::restore(st.db.clone(), zip).await?;
    Ok(Json(json!({ "ok": true, "safety": safety })))
}

/// What a reset would delete, for the dialog.
async fn get_reset(State(st): State<AppState>) -> ApiResult<Value> {
    let areas = crate::reset::AREAS
        .iter()
        .map(|a| Ok(json!({ "key": a.key, "label": a.label, "hint": a.hint, "on": a.on, "count": st.db.reset_count(a)? })))
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Json(json!({ "areas": areas, "offers": st.db.running_offers()?, "confirm": crate::reset::CONFIRM })))
}

async fn post_reset(State(st): State<AppState>, _: Confirmed, Json(r): Json<crate::reset::ResetInput>) -> ApiResult<Value> {
    Ok(Json(json!(crate::reset::run(st.db.clone(), r).await?)))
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

// ---------- labels ----------

async fn get_labels(State(st): State<AppState>) -> ApiResult<Value> {
    let c = st.db.company();
    Ok(Json(json!({
        "settings": st.db.label_settings(),
        "default_sheet": crate::labels::Sheet::default(),
        "has_logo": st.db.logo().is_some(),
        "website": c.website,
    })))
}

async fn put_labels(State(st): State<AppState>, Json(s): Json<crate::labels::LabelSettings>) -> ApiResult<Value> {
    st.db.save_label_settings(&s)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct UsedPlaces {
    used: Vec<usize>,
}

async fn put_ship_used(State(st): State<AppState>, Json(u): Json<UsedPlaces>) -> ApiResult<Value> {
    Ok(Json(json!({ "used": st.db.set_ship_used(&u.used)? })))
}

async fn label_preview(State(st): State<AppState>, Json(j): Json<crate::labels::Job>) -> ApiResult<Value> {
    let (svg, warning) = crate::labels::preview(&j.sheet, &j.design, &st.db.company(), st.db.logo().as_deref())?;
    Ok(Json(json!({ "svg": svg, "warning": warning })))
}

#[derive(Deserialize)]
struct LabelQuery {
    /// The job as JSON.
    job: String,
}

async fn label_pdf(State(st): State<AppState>, Query(q): Query<LabelQuery>) -> Result<Response, ApiError> {
    let job: crate::labels::Job = serde_json::from_str(&q.job).map_err(|e| format!("Ungültige Angaben: {e}"))?;
    let pdf = crate::labels::render(&job, &st.db.company(), st.db.logo().as_deref())?;
    Ok(pdf_response(pdf, if job.outline { "Etiketten-Testdruck" } else { "Etiketten" }))
}

async fn put_product_labels(State(st): State<AppState>, Json(p): Json<crate::labels::ProductLabels>) -> ApiResult<Value> {
    st.db.save_product_labels(&p)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LabelRowsQuery {
    /// Ids with commas in between.
    jobs: String,
    products: String,
    order: Option<i64>,
}

async fn product_label_rows(State(st): State<AppState>, Query(q): Query<LabelRowsQuery>) -> ApiResult<Value> {
    let ids = |s: &str| s.split(',').filter_map(|n| n.trim().parse().ok()).take(500).collect();
    let wanted = crate::labels::Wanted { jobs: ids(&q.jobs), products: ids(&q.products), order: q.order };
    Ok(Json(json!({ "rows": st.db.product_label_rows(&wanted)? })))
}

async fn product_label_preview(State(st): State<AppState>, Json(j): Json<crate::labels::ProductJob>) -> ApiResult<Value> {
    let (svgs, warning) = crate::labels::preview_products(&j.sheet, &j.design, &j.rows, &st.db.company(), st.db.logo().as_deref())?;
    Ok(Json(json!({ "svgs": svgs, "warning": warning })))
}

async fn product_label_pdf(State(st): State<AppState>, Query(q): Query<LabelQuery>) -> Result<Response, ApiError> {
    let job: crate::labels::ProductJob = serde_json::from_str(&q.job).map_err(|e| format!("Ungültige Angaben: {e}"))?;
    let pdf = crate::labels::render_products(&job, &st.db.company(), st.db.logo().as_deref())?;
    Ok(pdf_response(pdf, if job.outline { "Produktetiketten-Testdruck" } else { "Produktetiketten" }))
}

// ---------- shipping labels ----------

async fn upload_ship_label(State(st): State<AppState>, Path(id): Path<i64>, mut mp: Multipart) -> ApiResult<Value> {
    let mut ids = Vec::new();
    while let Some(field) = mp.next_field().await.map_err(upload_error)? {
        let name = field.file_name().unwrap_or("").to_string();
        let data = field.bytes().await.map_err(upload_error)?;
        let copy = data.clone();
        crate::ship_labels::run(move || crate::ship_labels::check(&copy)).await?;
        ids.push(st.db.add_ship_label(id, &name, &data)?);
    }
    Ok(Json(json!({ "ids": ids })))
}

fn ship_label(st: &AppState, id: i64) -> Result<(i64, String, Vec<u8>), ApiError> {
    st.db.ship_label(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Versandlabel nicht gefunden".into()))
}

async fn download_ship_label(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let (order, ct, data) = ship_label(&st, id)?;
    let ext = if ct == "image/png" { "png" } else { "pdf" };
    let name = format!("Versandlabel-{}.{ext}", crate::orders::order_number(order));
    Ok(([(header::CONTENT_TYPE, ct), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\""))], data).into_response())
}

async fn delete_ship_label(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_ship_label(id)?;
    Ok(Json(json!({ "ok": true })))
}

fn ship_job(q: &LabelQuery) -> Result<crate::ship_labels::Job, ApiError> {
    Ok(serde_json::from_str(&q.job).map_err(|e| format!("Ungültige Angaben: {e}"))?)
}

async fn ship_label_plan(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<LabelQuery>) -> ApiResult<crate::ship_labels::Plan> {
    let (job, (_, _, data)) = (ship_job(&q)?, ship_label(&st, id)?);
    Ok(Json(crate::ship_labels::run(move || crate::ship_labels::plan(&data, &job)).await?))
}

async fn ship_label_preview(State(st): State<AppState>, Path((id, page)): Path<(i64, usize)>) -> Result<Response, ApiError> {
    let (_, _, data) = ship_label(&st, id)?;
    let png = crate::ship_labels::run(move || crate::ship_labels::preview(&data, page)).await?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

async fn ship_label_pdf(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<LabelQuery>) -> Result<Response, ApiError> {
    let (job, (order, _, data)) = (ship_job(&q)?, ship_label(&st, id)?);
    let name = if job.outline { "Versandlabel-Testdruck".into() } else { format!("Versandlabel-{}", crate::orders::order_number(order)) };
    let pdf = crate::ship_labels::run(move || crate::ship_labels::render(&data, &job)).await?;
    Ok(pdf_response(pdf, &name))
}

// ---------- shop ----------

async fn shop_options(State(st): State<AppState>) -> ApiResult<Value> {
    let shop = st.db.shop_settings();
    let colors = st.db.shop_colors()?;
    let materials = crate::shop::options(&st.db.shop_spools()?, &st.db.materials()?, &shop, &colors);
    let qualities: Vec<Value> = shop
        .qualities
        .iter()
        .map(|q| json!({ "key": q.key, "name": q.name, "name_en": q.name_en, "layer_mm": q.layer_mm, "infill_pct": q.infill_pct }))
        .collect();
    Ok(Json(json!({
        "materials": materials,
        // only these colors, no request for another one
        "fixed_colors": !colors.is_empty(),
        "qualities": qualities,
        "max_size_mm": shop.max_size_mm,
        "min_price": shop.min_price,
        "max_quantity": shop.max_quantity,
        "max_items": crate::shop::MAX_ITEMS,
        "currency": "EUR",
        "small_business": st.db.company().small_business,
    })))
}

/// What a shop request puts into the parcel.
fn request_load(items: &[crate::shop::EstimateRequest], estimates: &[crate::shop::Estimate]) -> crate::parcel::Load {
    let pieces = |r: &crate::shop::EstimateRequest| r.quantity.max(1);
    crate::parcel::Load::of_all(items.iter().zip(estimates).map(|(r, e)| (e.grams * pieces(r) as f64, r.size_mm, pieces(r))))
}

/// Price of a shop request with one or more files, sold together and sent in one parcel.
fn run_estimates(db: &Db, items: &[crate::shop::EstimateRequest]) -> Result<crate::shop::Estimates, String> {
    if items.len() > crate::shop::MAX_ITEMS {
        return Err(format!("Höchstens {} Dateien", crate::shop::MAX_ITEMS));
    }
    let (shop, prints) = (db.shop_settings(), crate::throughput::prints(db));
    let basis: Vec<_> = items
        .iter()
        .map(|r| crate::shop::Basis {
            // print time with the throughput learned from finished prints, where the quality follows it
            shop: crate::throughput::apply(&shop, &prints, &r.material),
            learned: crate::power_stats::guess(db, None, Some(&r.material), None),
        })
        .collect();
    let (spools, materials, settings) = (db.shop_spools()?, db.materials()?, db.settings());
    let estimate = |fees| crate::shop::estimate_all(items, &basis, &spools, &materials, &settings, fees);
    // every request is sold on eBay (Niklas, 2026-12-25), which takes its fees from the shipping,
    // too: the cheapest method for this size and weight
    let load = request_load(items, &estimate(None)?.items);
    let shipping = db.method_for(&load).map_or(0.0, |m| m.price);
    let mut all = estimate(Some(crate::shop::SaleFees { fees: db.ebay_settings().channel_fees(), shipping }))?;
    all.total.shipping = db.shipping_price(&load);
    Ok(all)
}

fn run_estimate(db: &Db, r: &crate::shop::EstimateRequest) -> Result<crate::shop::Estimate, String> {
    Ok(run_estimates(db, std::slice::from_ref(r))?.total)
}

/// One file, or several as `items`.
#[derive(Deserialize)]
struct EstimateInput {
    #[serde(default)]
    items: Vec<crate::shop::EstimateRequest>,
    #[serde(flatten)]
    one: crate::shop::EstimateRequest,
}

async fn shop_estimate(State(st): State<AppState>, Json(r): Json<EstimateInput>) -> ApiResult<Value> {
    if r.items.is_empty() {
        return Ok(Json(json!(run_estimate(&st.db, &r.one)?)));
    }
    let all = run_estimates(&st.db, &r.items)?;
    let t = &all.total;
    let items: Vec<Value> =
        all.items.iter().map(|e| json!({ "grams": e.grams, "hours": e.hours, "price": e.price, "price_per_piece": e.price_per_piece, "fits": e.fits, "available": e.available })).collect();
    Ok(Json(json!({ "price": t.price, "low": t.low, "high": t.high, "shipping": t.shipping, "fits": t.fits, "available": t.available, "binding": false, "items": items })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ShopDiscountQuery {
    code: String,
    /// Price of the request without the discount (optional, for a minimum order value).
    subtotal: Option<f64>,
}

#[derive(Deserialize)]
struct DeletionCheck {
    challenge_code: String,
}

/// eBay checks the address for its account deletion notices, handed over by the shop.
async fn ebay_deletion_check(State(st): State<AppState>, Query(q): Query<DeletionCheck>) -> ApiResult<Value> {
    Ok(Json(json!({ "challengeResponse": crate::ebay_deletion::challenge(&st.db, &q.challenge_code)? })))
}

/// An eBay user closed the account. Anything but 2xx makes eBay send the notice again.
async fn ebay_deletion_notice(State(st): State<AppState>, headers: HeaderMap, body: axum::body::Bytes) -> Result<StatusCode, ApiError> {
    use crate::ebay_deletion::Refused;
    let signature = headers.get("x-ebay-signature").and_then(|v| v.to_str().ok()).unwrap_or("");
    match crate::ebay_deletion::receive(&st.db, signature, &body).await {
        Ok(_) => Ok(StatusCode::NO_CONTENT),
        Err(Refused::Forged(e)) => Err(ApiError(StatusCode::PRECONDITION_FAILED, e.into())),
        Err(Refused::Later(e)) => {
            tracing::warn!("eBay-Löschmeldung nicht angenommen: {e}");
            Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "Gerade nicht möglich".into()))
        }
    }
}

/// For the shop: is the discount code valid? Answers 200 in both cases.
async fn shop_discount(State(st): State<AppState>, Json(q): Json<ShopDiscountQuery>) -> ApiResult<Value> {
    let code = crate::discounts::normalize(&q.code);
    Ok(Json(match st.db.check_discount(&code, q.subtotal, None) {
        Ok(d) => json!({
            "valid": true,
            "code": d.code,
            "kind": d.kind,
            "value": d.value,
            "min_total": d.min_total,
            "label": d.short(),
            "amount": q.subtotal.map(|s| d.amount(s)),
        }),
        Err(r) => {
            let min_total = (r.reason == "min_total").then(|| st.db.discount_code(&code).ok().flatten().map(|d| d.min_total)).flatten();
            json!({ "valid": false, "code": code, "reason": r.reason, "message": r.message, "min_total": min_total })
        }
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ShopCustomer {
    name: String,
    email: String,
    phone: String,
    address: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ShopItem {
    file_name: String,
    /// Filament numbers in the slicer that belong to the `colors`.
    color_slots: Vec<usize>,
    #[serde(flatten)]
    estimate: crate::shop::EstimateRequest,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ShopRequest {
    reference: String,
    language: String,
    customer: ShopCustomer,
    message: String,
    item: ShopItem,
    /// Several files in one request, instead of `item`.
    items: Vec<ShopItem>,
    discount_code: String,
    /// Handed over later, as Layra was not reachable: the shop has written to the customer already.
    confirmed: bool,
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

fn upload_error(e: axum::extract::multipart::MultipartError) -> ApiError {
    match e.status() {
        StatusCode::PAYLOAD_TOO_LARGE => ApiError(StatusCode::PAYLOAD_TOO_LARGE, "Die Datei ist zu groß".into()),
        status => ApiError(status, format!("Upload: {e}")),
    }
}

/// Chosen colors of the list for the shop that have to be bought first.
fn missing_colors(db: &Db, r: &crate::shop::EstimateRequest) -> Result<Vec<String>, String> {
    let chosen = |c: &str| std::iter::once(&r.color).filter(|_| r.colors.is_empty()).chain(&r.colors).any(|x| x.trim().eq_ignore_ascii_case(c));
    let stock = db.shop_color_stock()?;
    Ok(stock.into_iter().filter(|c| !c.in_stock && c.color.material.eq_ignore_ascii_case(r.material.trim()) && chosen(&c.color.name)).map(|c| c.color.name).collect())
}

/// Copy of the customer's file with the chosen filaments, one at a time (the file is unpacked in memory).
async fn recolor_file(db: &Db, data: Vec<u8>, slots: &[usize], r: &crate::shop::EstimateRequest) -> Result<crate::recolor::Recolored, String> {
    static ONE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let (spools, listed) = (db.shop_spools()?, db.shop_colors()?);
    let hex = |color: &str| {
        let wanted = |material: &str, name: &str| material.eq_ignore_ascii_case(r.material.trim()) && name.trim().eq_ignore_ascii_case(color);
        let of_spool = spools.iter().find(|s| wanted(&s.material, &s.color_name)).map(|s| s.color_hex.trim());
        let h = of_spool.or_else(|| listed.iter().find(|c| wanted(&c.material, &c.name)).map(|c| c.hex.as_str()))?;
        (h.len() == 7 && h.starts_with('#') && h[1..].bytes().all(|b| b.is_ascii_hexdigit())).then(|| h.to_uppercase())
    };
    if slots.contains(&0) {
        return Err("die Zuordnung der Farben ist nicht eindeutig".into());
    }
    let choices: Vec<_> = slots.iter().zip(&r.colors).map(|(&slot, c)| crate::recolor::Choice { slot, color: c.clone(), hex: hex(c) }).collect();
    let permit = ONE.acquire().await.map_err(|e| e.to_string())?;
    let copy = tokio::task::spawn_blocking(move || {
        let _permit = permit; // held until it is done, also when nobody waits any more
        crate::recolor::recolor(&data, &choices)
    });
    copy.await.map_err(|_| "die Datei ließ sich nicht umschreiben".to_string())?
}

async fn shop_request(State(st): State<AppState>, mut mp: Multipart) -> ApiResult<Value> {
    let mut data: Option<ShopRequest> = None;
    let mut files: Vec<(String, String, Vec<u8>)> = Vec::new();
    while let Some(field) = mp.next_field().await.map_err(|e| bad(format!("Ungültige Anfrage: {e}")))? {
        match field.name().unwrap_or("") {
            "data" => {
                let text = field.text().await.map_err(|e| bad(e.to_string()))?;
                data = Some(serde_json::from_str(&text).map_err(|e| bad(format!("Feld data: {e}")))?);
            }
            // 3D files of the request (STL, 3MF, OBJ, AMF …) in the order of the items: "file0", "file1" …;
            // "stl" is the historic field name for a single one
            n if n == "stl" || n.starts_with("file") => {
                if files.len() == crate::shop::MAX_ITEMS {
                    return Err(bad(format!("Höchstens {} Dateien", crate::shop::MAX_ITEMS)));
                }
                let name = field.file_name().unwrap_or("modell.stl").to_string();
                let ct = field.content_type().unwrap_or("application/octet-stream").to_string();
                let bytes = field.bytes().await.map_err(|e| bad(format!("Datei: {e}")))?;
                files.push((name, ct, bytes.into()));
            }
            _ => {}
        }
    }
    let mut r = data.ok_or_else(|| bad("Feld data fehlt"))?;
    // anyone can fill in the form of the shop
    use crate::shop::{clean_line, clean_text};
    r.customer.name = clean_line(&r.customer.name, 120);
    r.customer.email = r.customer.email.trim().to_string();
    r.customer.phone = clean_line(&r.customer.phone, 60);
    r.customer.address = clean_text(&r.customer.address, 500);
    r.reference = clean_line(&r.reference, 60);
    r.message = clean_text(&r.message, 5000);
    r.discount_code = clean_line(&r.discount_code, 60);
    if r.items.is_empty() {
        r.items.push(std::mem::take(&mut r.item));
    }
    if r.items.len() > 1 && r.items.len() != files.len() {
        return Err(bad("Zu jeder Position gehört genau eine Datei"));
    }
    for ShopItem { estimate: e, .. } in &mut r.items {
        e.colors.truncate(crate::shop::MAX_COLORS);
        e.colors.iter_mut().for_each(|c| *c = clean_line(c, 60));
        e.color = clean_line(&e.color, 60 * e.colors.len().max(1));
        // "Andere" in the form of the shop
        if e.color == "other" {
            e.color.clear();
        }
    }
    if r.customer.name.is_empty() || r.customer.email.len() > 254 || r.customer.email.parse::<lettre::Address>().is_err() {
        return Err(bad("Name oder gültige E-Mail-Adresse des Kunden fehlt"));
    }
    let requests: Vec<_> = r.items.iter().map(|i| i.estimate.clone()).collect();
    let estimates = run_estimates(&st.db, &requests)?;
    let estimate = estimates.total.clone();
    let shop = st.db.shop_settings();
    let mut note = format!("Shop-Anfrage {}", r.reference.trim());
    if !r.customer.phone.trim().is_empty() {
        note += &format!("\nTelefon: {}", r.customer.phone.trim());
    }
    let mut parts: Vec<crate::mail::RequestPart> = Vec::new();
    let mut recolored = Vec::new();
    let mut lacking: Vec<String> = Vec::new();
    for (i, (item, e)) in r.items.iter().zip(&estimates.items).enumerate() {
        let file = files.get(i);
        let file_name = [item.file_name.as_str(), file.map(|f| f.0.as_str()).unwrap_or("")]
            .iter()
            .map(|n| clean_line(n.rsplit(['/', '\\']).next().unwrap_or(""), 120))
            .find(|n| !n.is_empty())
            .unwrap_or_else(|| "Modell".into());
        let chosen = &item.estimate;
        let quality = shop.qualities.iter().find(|q| q.key.eq_ignore_ascii_case(chosen.quality.trim())).map_or_else(|| chosen.quality.clone(), |q| q.name.clone());
        let material = chosen.material.trim().to_uppercase();
        for color in missing_colors(&st.db, chosen)? {
            let color = format!("{material} {color}");
            if !lacking.contains(&color) {
                lacking.push(color);
            }
        }
        if let Some((name, _, bytes)) = file.filter(|_| !item.color_slots.is_empty() && item.color_slots.len() == chosen.colors.len()) {
            match recolor_file(&st.db, bytes.clone(), &item.color_slots, chosen).await {
                Ok(c) => {
                    let list: Vec<String> = c.filaments.iter().enumerate().map(|(i, f)| format!("{} = {f}", i + 1)).collect();
                    let copy = crate::recolor::copy_name(name);
                    note += &format!("\nDruckdatei {copy}: Filamente zugeordnet, {}.", list.join(", "));
                    if !c.shows_colors {
                        note += " Die Farbtöne bitte im Slicer einstellen, in der Datei des Kunden sind keine hinterlegt.";
                    }
                    recolored.push((copy, c.data));
                }
                Err(e) => {
                    let which = if r.items.len() > 1 { format!(" von {file_name}") } else { String::new() };
                    note += &format!("\nFarben{which} bitte im Slicer selbst zuordnen, es gibt nur die Originaldatei: {e}.");
                }
            }
        }
        parts.push(crate::mail::RequestPart {
            file_name,
            material,
            color: if chosen.color.is_empty() { crate::shop::COLOR_OPEN.to_string() } else { chosen.color.clone() },
            quality,
            quantity: chosen.quantity.max(1),
            estimate: e.clone(),
        });
    }
    if !lacking.is_empty() {
        note += &format!("\nNicht genug auf Lager: {}.", lacking.join(", "));
    }
    let more = match parts.len() {
        1 => String::new(),
        2 => " und 1 weiteres Teil".to_string(),
        n => format!(" und {} weitere Teile", n - 1),
    };
    let order = OrderInput {
        title: format!("Anfrage: {}{more}", print_name(&parts[0].file_name)),
        customer_name: r.customer.name.clone(),
        customer_address: r.customer.address.clone(),
        customer_email: r.customer.email.clone(),
        status: None,
        note,
    };
    // the whole order or nothing, and not twice if the shop did not get the answer the first time
    let made = st.db.atomic(|| -> Result<_, ApiError> {
        if let Some(o) = st.db.shop_order(&r.reference)?.filter(|o| o.customer_email.eq_ignore_ascii_case(&r.customer.email)) {
            return Ok(Err(o));
        }
        let id = st.db.create_request(&order, "shop", &r.reference, &r.message, &r.language)?;
        for (p, chosen) in parts.iter().zip(&requests) {
            let [x, y, z] = chosen.size_mm.map(f64::round);
            let item_id = st.db.add_item(
                id,
                &ItemInput {
                    job_id: None,
                    description: format!("3D-Druck: {}\n{}, {}, Qualität {}\nca. {x} × {y} × {z} mm", print_name(&p.file_name), p.material, p.color, p.quality),
                    quantity: Some(p.quantity as f64),
                    unit_price: p.estimate.price_per_piece,
                    cost: p.estimate.cost_per_piece,
                },
            )?;
            // how the price came about, for the owner only
            if let Some(c) = p.estimate.calc.clone() {
                st.db.save_item_calc(item_id, c)?;
            }
        }
        // the quote needs the shipping, the owner can choose another method
        if let Some(m) = st.db.method_for(&request_load(&requests, &estimates.items)) {
            st.db.set_order_shipping_item(id, m.id)?;
        }
        for (name, ct, bytes) in &files {
            st.db.add_file(id, name, ct, bytes)?;
        }
        for (name, bytes) in &recolored {
            st.db.add_file(id, name, "model/3mf", bytes)?;
        }
        // discount code: a code that does not fit (any more) does not stop the request
        let mut discount: Option<crate::discounts::DiscountCode> = None;
        let mut discount_error: Option<Value> = None;
        if !r.discount_code.trim().is_empty() {
            let code = crate::discounts::normalize(&r.discount_code);
            match st.db.check_discount(&code, Some(st.db.discountable_total(id)?), Some(id)) {
                Ok(_) => discount = st.db.apply_discount(id, &code).ok().flatten(),
                Err(rej) => {
                    let o = st.db.order(id)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())?;
                    let note = format!("{}\nRabattcode {code} nicht angewendet: {}", o.note, rej.message);
                    st.db.update_order(id, &OrderInput { status: Some(o.status), note, ..order.clone() })?;
                    discount_error = Some(json!({ "code": code, "reason": rej.reason, "message": rej.message }));
                }
            }
        }
        Ok(Ok((id, discount, discount_error)))
    })?;
    let (id, discount, discount_error) = match made {
        Ok(new) => new,
        Err(o) => {
            return Ok(Json(json!({
                "order_id": o.id,
                "number": crate::orders::order_number(o.id),
                "status": o.status,
                "estimate": estimate,
                "mail": { "customer": true, "owner": true },
                "discount": null,
                "discount_error": null,
                "known": true,
            })))
        }
    };

    // mails in the background, the shop does not wait for the SMTP server
    let mail = st.db.mail_settings();
    let ebay = st.db.ebay_settings();
    let auto_ebay = ebay.auto == crate::ebay::AUTO_REQUEST && ebay.ready() && estimate.fits;
    // the shop has confirmed a late one itself, but does not know the link to eBay
    let send_customer = mail.configured() && mail.confirm_requests && (!r.confirmed || auto_ebay);
    let send_owner = mail.configured() && mail.notify_owner;
    if send_customer || send_owner || auto_ebay {
        let db = st.db.clone();
        let est = estimate.clone();
        let disc = discount.clone();
        crate::tasks::go(async move {
            let Ok(Some(o)) = db.order(id) else { return };
            let company = db.company();
            let info = crate::mail::RequestInfo {
                parts: &parts,
                estimate: &est,
                discount: disc.as_ref(),
                status_url: shop.status_url(&crate::orders::order_number(id)),
            };
            // eBay listing at the guide price, so the customer can buy right away
            let ebay_url = if auto_ebay {
                match crate::ebay::create_listing(&db, id).await {
                    Ok(l) => Some((l.url, l.price)),
                    Err(e) => {
                        tracing::warn!("eBay-Angebot für Anfrage {}: {e}", crate::orders::order_number(id));
                        None
                    }
                }
            } else {
                None
            };
            if send_customer {
                let (subject, mut body) = crate::mail::request_confirmation(&company, &o, &info);
                if let Some((url, price)) = &ebay_url {
                    body = crate::mail::with_ebay_link(&body, url, &o.language, Some(*price));
                }
                let m = crate::mail::Mail {
                    to: o.customer_email.clone(),
                    subject,
                    body,
                    reply_to: None,
                    attachments: Vec::new(),
                    to_customer: true,
                    answers: None,
                };
                let _ = crate::mail::send_logged(&db, Some(id), "bestaetigung", m).await;
            }
            if send_owner {
                crate::order_notice::send_request(&db, &o, &info, files).await;
            }
        });
    }
    Ok(Json(json!({
        "order_id": id,
        "number": crate::orders::order_number(id),
        "status": "anfrage",
        "estimate": estimate,
        "mail": { "customer": send_customer, "owner": send_owner },
        "discount": discount.as_ref().map(|d| json!({ "code": d.code, "kind": d.kind, "value": d.value, "label": d.short(), "amount": d.amount(estimate.price) })),
        "discount_error": discount_error,
    })))
}

/// Somebody asks for an article in the shop. It goes to eBay when the owner confirms it.
async fn shop_article_request(State(st): State<AppState>, Json(r): Json<crate::article_requests::RequestInput>) -> ApiResult<Value> {
    let (r, new) = crate::article_requests::create(&st.db, &r)?;
    let mail = st.db.mail_settings();
    let send_customer = mail.configured() && mail.confirm_requests;
    let send_owner = mail.configured() && mail.notify_owner;
    if new {
        // in the background, the shop does not wait for the mail server
        let db = st.db.clone();
        crate::tasks::go(async move { crate::article_requests::notify(&db, &r, send_customer, send_owner).await });
    }
    Ok(Json(json!({ "ok": true, "mail": { "customer": send_customer, "owner": send_owner } })))
}

async fn get_article_requests(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::article_requests::overview(&st.db)?))
}

/// The article goes to eBay and the customer gets the link.
async fn confirm_article_request(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!({ "url": crate::article_requests::confirm(&st.db, id).await? })))
}

async fn get_article_message(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<MessageKind>) -> ApiResult<Value> {
    Ok(Json(json!(crate::article_requests::message(&st.db, id, &q.kind)?)))
}

async fn post_article_message(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<crate::article_requests::Answer>) -> ApiResult<Value> {
    crate::article_requests::answer(&st.db, id, &m).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct StatusQuery {
    #[serde(default)]
    email: String,
}

const STATUS_TEXT: &[(&str, &str, &str)] = &[
    ("anfrage", "Anfrage eingegangen, wird geprüft", "Request received, being reviewed"),
    ("angebot", "Angebot verschickt", "Quote sent"),
    ("offen", "Auftrag angenommen", "Order accepted"),
    ("in_arbeit", "Wird gedruckt", "Printing"),
    ("fertig", "Fertig", "Finished"),
    ("abgerechnet", "Abgeschlossen", "Completed"),
    ("storniert", "Storniert", "Cancelled"),
];

async fn shop_request_status(State(st): State<AppState>, Path(number): Path<String>, Query(q): Query<StatusQuery>) -> ApiResult<Value> {
    let not_found = || ApiError(StatusCode::NOT_FOUND, "Anfrage nicht gefunden".into());
    // the customer of a late request has only got the number of the shop
    let o = match crate::orders::parse_order_number(&number) {
        Some(id) => st.db.order(id)?,
        None => st.db.shop_order(&number)?,
    };
    let o = o.ok_or_else(not_found)?;
    let id = o.id;
    if q.email.trim().is_empty() || !o.customer_email.trim().eq_ignore_ascii_case(q.email.trim()) {
        return Err(not_found());
    }
    let (_, de, en) = STATUS_TEXT.iter().find(|(k, _, _)| *k == o.status).copied().unwrap_or(("", "", ""));
    let ebay_url = st.db.ebay_listing(id).filter(|l| l.status == "aktiv").map(|l| l.url);
    let mut v = json!(crate::workflow::customer_view(&st.db, &o)?);
    v["number"] = json!(crate::orders::order_number(id));
    v["status"] = json!(o.status);
    v["status_text"] = json!(de);
    v["status_text_en"] = json!(en);
    v["ebay_url"] = json!(ebay_url);
    Ok(Json(v))
}

// ---------- settings: shop and mail ----------

async fn get_shop_settings(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!(st.db.shop_settings())))
}

/// Throughput that applies to each quality, for the materials of the shop and those printed so far
/// (Einstellungen → Shop).
async fn get_throughput(State(st): State<AppState>) -> ApiResult<Value> {
    let db = &st.db;
    let shop = db.shop_settings();
    let offered = crate::shop::options(&db.shop_spools()?, &db.materials()?, &shop, &db.shop_colors()?);
    let materials = offered.into_iter().map(|m| m.name).collect();
    Ok(Json(json!(crate::throughput::overview(&shop, &crate::throughput::prints(db), materials))))
}

async fn put_shop_settings(State(st): State<AppState>, Json(s): Json<crate::shop::ShopSettings>) -> ApiResult<Value> {
    st.db.save_shop_settings(&s)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_mail_settings(State(st): State<AppState>) -> ApiResult<Value> {
    let mut m = st.db.mail_settings();
    let has_password = !m.password.is_empty();
    let has_imap_password = !m.imap_password.is_empty();
    m.password.clear();
    m.imap_password.clear();
    Ok(Json(json!({ "mail": m, "has_password": has_password, "has_imap_password": has_imap_password })))
}

async fn put_mail_settings(
    State(st): State<AppState>,
    axum::Extension(who): axum::Extension<Caller>,
    Json(mut m): Json<crate::mail::MailSettings>,
) -> ApiResult<Value> {
    // an empty password field keeps the stored password
    let old = st.db.mail_settings();
    let typed = !(if m.imap_username.trim().is_empty() || m.imap_password.is_empty() { &m.password } else { &m.imap_password }).is_empty();
    if m.imap_password.is_empty() {
        m.imap_password = old.imap_password.clone();
    }
    if !typed && !m.imap_host.trim().is_empty() && (m.imap_host.trim(), m.imap_port, &m.imap_security) != (&old.imap_host, old.imap_port, &old.imap_security) {
        confirmed(&who)?; // a stored one would go to another server
    }
    if m.password.is_empty() {
        if !old.password.is_empty() && (&m.host, m.port, &m.security) != (&old.host, old.port, &old.security) {
            confirmed(&who)?; // it would go to another server
        }
        m.password = old.password;
    }
    m.check()?;
    st.db.save_mail_settings(&m)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct MailTest {
    to: String,
}

async fn mail_test(State(st): State<AppState>, Json(t): Json<MailTest>) -> ApiResult<Value> {
    let company = st.db.company();
    let m = crate::mail::Mail {
        to: t.to,
        subject: format!("Testmail von Layra{}", if company.name.is_empty() { String::new() } else { format!(" ({})", company.name) }),
        body: "Das E-Mail-Konto in Layra ist richtig eingerichtet.\n".into(),
        reply_to: None,
        attachments: Vec::new(),
        to_customer: false,
        answers: None,
    };
    crate::mail::send(&st.db.mail_settings(), m).await?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- inbox ----------

fn inbox_state(db: &Db) -> Result<Value, String> {
    Ok(json!({ "on": db.mail_settings().inbox().is_some(), "unread": db.inbox_unread()? }))
}

async fn get_inbox(State(st): State<AppState>) -> ApiResult<Value> {
    let mut v = inbox_state(&st.db)?;
    v["status"] = json!(crate::inbox::status(&st.db));
    v["keep_days"] = json!(crate::inbox::KEEP_DAYS);
    v["mails"] = json!(st.db.inbox()?);
    Ok(Json(v))
}

async fn fetch_inbox(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "found": crate::inbox::fetch(&st.db).await? })))
}

#[derive(Deserialize)]
struct InboxSeen {
    seen: bool,
}

async fn update_inbox_mail(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<InboxSeen>) -> ApiResult<Value> {
    st.db.set_inbox_seen(id, m.seen)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_inbox_mail(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_inbox_mail(id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct InboxOrder {
    order_id: Option<i64>,
}

async fn put_inbox_order(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<InboxOrder>) -> ApiResult<Value> {
    st.db.set_inbox_order(id, m.order_id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_inbox_answer(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let (to, d) = crate::inbox::draft(&st.db, id)?;
    Ok(Json(json!({ "to": to, "subject": d.subject, "body": d.body })))
}

async fn post_inbox_answer(State(st): State<AppState>, Path(id): Path<i64>, Json(t): Json<MailText>) -> ApiResult<Value> {
    crate::inbox::answer(&st.db, id, t).await?;
    Ok(Json(json!({ "ok": true })))
}

/// Always a download: it comes from strangers and must not open as a page of Layra.
async fn download_inbox_file(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let (name, _, data) = st.db.inbox_file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Datei nicht gefunden".into()))?;
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    let headers = [(header::CONTENT_TYPE, "application/octet-stream".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{ascii}\""))];
    Ok((headers, data).into_response())
}

async fn inbox_file_to_order(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.inbox_file_to_order(id)? })))
}

/// Mails the owner what waits for them right now.
async fn send_reminder(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "points": crate::reminder::send_now(&st.db).await? })))
}

// ---------- files ----------

async fn upload_file(State(st): State<AppState>, Path(id): Path<i64>, mut mp: Multipart) -> ApiResult<Value> {
    let mut ids = Vec::new();
    while let Some(field) = mp.next_field().await.map_err(upload_error)? {
        let name = field.file_name().unwrap_or("datei").to_string();
        let ct = field.content_type().unwrap_or("application/octet-stream").to_string();
        let bytes = field.bytes().await.map_err(upload_error)?;
        if crate::slicer::is_gcode(&name) {
            // only the values are kept
            if let (_, Some(s)) = read_slice(name.clone(), bytes.to_vec()).await? {
                let file = st.db.add_file(id, &name, &ct, &[])?;
                st.db.set_file_sliced(file, &s)?;
                ids.push(file);
                continue;
            }
        }
        ids.push(st.db.add_file(id, &name, &ct, &bytes)?);
    }
    // files that come from the slicer tell how long the print takes and what it needs
    let sliced = sliced_files(&st.db, id, &ids).await?;
    let sliced = if sliced.is_empty() { Value::Null } else { take_slices(&st.db, id, &sliced).await? };
    Ok(Json(json!({ "ids": ids, "sliced": sliced })))
}

async fn download_file(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let (f, data) = st.db.file(id)?.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Datei nicht gefunden".into()))?;
    if data.is_empty() && f.sliced.is_some() {
        return Err(ApiError(StatusCode::NOT_FOUND, "Von dieser Druckdatei hat Layra nur Druckzeit und Filament gespeichert".into()));
    }
    let name = crate::workflow::tagged_name(f.order_id, &f.name);
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || ".-_".contains(c) { c } else { '_' }).collect();
    Ok((
        [
            (header::CONTENT_TYPE, f.content_type.clone()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{ascii}\"")),
        ],
        data,
    )
        .into_response())
}

async fn delete_file(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_file(id)?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- mails with PDF ----------

use crate::quotes::MailText;

// ---------- AI texts ----------

async fn get_ai_settings(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(st.db.ai_settings().public()))
}

async fn put_ai_settings(State(st): State<AppState>, Json(s): Json<crate::ai::AiSettings>) -> ApiResult<Value> {
    st.db.save_ai_settings(s)?;
    Ok(Json(st.db.ai_settings().public()))
}

async fn ai_generate(State(st): State<AppState>, Json(r): Json<crate::ai::GenerateRequest>) -> ApiResult<crate::ai::Generated> {
    Ok(Json(crate::ai::generate(&st.db, &r).await.map_err(bad)?))
}

// ---------- eBay ----------

async fn get_ebay_settings(State(st): State<AppState>) -> ApiResult<Value> {
    let s = st.db.ebay_settings();
    let mut v = s.public();
    v["orders_checked"] = json!(st.db.setting("ebay_orders_checked"));
    // what the offers say about the manufacturer, null while the company data are not complete
    let maker = crate::ebay::regulatory(&st.db, &crate::ebay::EbaySettings { manufacturer: true, ..s });
    v["maker"] = maker.map_or(Value::Null, |m| m["manufacturer"].clone());
    v["deletion"] = json!(st.db.ebay_deletion()?);
    v["deletion"]["url"] = json!(st.db.ebay_deletion_url());
    Ok(Json(v))
}

async fn put_ebay_settings(State(st): State<AppState>, Json(s): Json<crate::ebay::EbaySettings>) -> ApiResult<Value> {
    crate::ebay_switch::save(&st.db, s).await?;
    Ok(Json(st.db.ebay_settings().public()))
}

async fn ebay_consent(State(st): State<AppState>) -> ApiResult<Value> {
    let s = st.db.ebay_settings();
    if !s.has_keys() {
        return Err(bad("Trage zuerst App ID, Cert ID und RuName ein und speichere"));
    }
    let state = format!("layra{}", chrono::Utc::now().timestamp());
    Ok(Json(json!({ "url": s.consent_url(&state) })))
}

#[derive(Deserialize)]
struct EbayCode {
    code: String,
}

async fn ebay_connect(State(st): State<AppState>, Json(c): Json<EbayCode>) -> ApiResult<Value> {
    let code = crate::ebay::extract_code(&c.code).ok_or_else(|| bad("Kein Code gefunden – füge die ganze Adresse ein, auf der eBay dich gelandet hat"))?;
    crate::ebay::connect(&st.db, &code).await?;
    if let Err(e) = crate::policies::sync_all(&st.db).await {
        tracing::warn!("eBay-Richtlinien: {e}");
    }
    Ok(Json(st.db.ebay_settings().public()))
}

async fn ebay_disconnect(State(st): State<AppState>) -> ApiResult<Value> {
    crate::ebay::disconnect(&st.db)?;
    Ok(Json(st.db.ebay_settings().public()))
}

async fn ebay_policies(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::policies::overview(&st.db).await?))
}

#[derive(Deserialize)]
struct CategoryQuery {
    #[serde(default)]
    q: String,
}

/// Categories eBay suggests for a name. A problem is part of the answer: the page asks by itself
/// while somebody types.
async fn ebay_categories(State(st): State<AppState>, Query(q): Query<CategoryQuery>) -> ApiResult<Value> {
    let sandbox = st.db.ebay_settings().sandbox;
    Ok(Json(match crate::taxonomy::search(&st.db, &q.q).await {
        Ok(list) => json!({ "categories": list, "sandbox": sandbox }),
        Err(e) => json!({ "categories": [], "sandbox": sandbox, "error": e }),
    }))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SpecificsInput {
    /// Empty: the category from the settings.
    category_id: String,
    /// Name, title and details of the article.
    text: String,
    filaments: Vec<crate::item_calc::Filament>,
    /// What the variants differ in.
    varies: Vec<String>,
}

/// What a category asks for, what Layra knows of it and what the settings say for all articles.
async fn ebay_specifics(State(st): State<AppState>, Json(r): Json<SpecificsInput>) -> ApiResult<Value> {
    let s = st.db.ebay_settings();
    let id = if r.category_id.trim().is_empty() { s.category_id.trim() } else { r.category_id.trim() };
    let general = crate::ebay::aspects_from(&s.aspects);
    if id.is_empty() {
        return Ok(Json(json!({ "category": null, "specifics": [], "known": {}, "general": general, "sandbox": s.sandbox })));
    }
    let category = crate::taxonomy::category(&st.db, id).await;
    let list = match &category {
        Ok(_) => crate::taxonomy::specifics(&st.db, id).await,
        Err(e) => Err(e.clone()),
    };
    let facts = crate::taxonomy::Facts { text: r.text, filaments: r.filaments, country: s.country.clone() };
    let error = category.as_ref().err().or(list.as_ref().err()).cloned();
    let list = list.unwrap_or_default();
    let known: serde_json::Map<String, Value> = crate::taxonomy::known(&list, &facts, &r.varies).into_iter().map(|(k, v)| (k, json!(v))).collect();
    Ok(Json(json!({ "category": category.ok(), "specifics": *list, "known": known, "general": general, "sandbox": s.sandbox, "error": error })))
}

async fn ebay_sandbox_policies(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::ebay::sandbox_policies(&st.db).await?))
}

#[derive(Deserialize)]
struct RefreshQuery {
    #[serde(default)]
    refresh: String,
}

async fn get_order_ebay(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<RefreshQuery>) -> ApiResult<Value> {
    let l = if q.refresh == "1" || q.refresh == "true" {
        match crate::ebay::refresh(&st.db, id).await {
            Ok(l) => {
                // just bought: name, address and payment come with the purchase
                let sold = l.as_ref().is_some_and(|l| l.status == "verkauft");
                if sold && st.db.ebay_order_for(id).is_none_or(|e| e.cancelled) {
                    if let Err(e) = crate::ebay_orders::fetch(&st.db).await {
                        tracing::warn!("eBay-Bestellungen: {e}");
                    }
                }
                l
            }
            Err(e) => {
                tracing::warn!("eBay-Status für {}: {e}", crate::orders::order_number(id));
                st.db.ebay_listing(id)
            }
        }
    } else {
        st.db.ebay_listing(id)
    };
    Ok(Json(json!(l)))
}

async fn create_order_ebay(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!(crate::ebay::create_listing(&st.db, id).await?)))
}

async fn ship_order_ebay(State(st): State<AppState>, Path(id): Path<i64>, Json(s): Json<crate::ebay_orders::ShipInput>) -> ApiResult<Value> {
    Ok(Json(json!(crate::ebay_orders::ship(&st.db, id, &s).await?)))
}

async fn sync_ebay_orders(State(st): State<AppState>) -> ApiResult<Value> {
    let changed = crate::ebay_orders::sync(&st.db).await?;
    let products = crate::ebay_products::refresh_all(&st.db).await.unwrap_or(0);
    Ok(Json(json!({ "changed": changed, "products": products })))
}

// ---------- Etsy ----------

/// Fee settings of the marketplaces, for the fee preview in the article dialog.
async fn get_fees(State(st): State<AppState>) -> ApiResult<Value> {
    let c = st.db.ebay_settings().channel_fees();
    let t = st.db.etsy_settings();
    Ok(Json(json!({
        "ebay": { "percent": c.rate * 100.0, "fixed": c.fixed, "fixed_high": c.fixed_high, "fixed_limit": c.limit },
        "etsy": { "transaction": t.fee_transaction, "payment_percent": t.fee_payment_percent, "payment_fixed": t.fee_payment_fixed,
                  "listing": t.fee_listing, "regulatory": t.fee_regulatory, "vat": t.fee_vat },
    })))
}

async fn get_etsy_settings(State(st): State<AppState>) -> ApiResult<Value> {
    let mut v = st.db.etsy_settings().public();
    v["orders_checked"] = json!(st.db.setting("etsy_orders_checked"));
    Ok(Json(v))
}

async fn put_etsy_settings(State(st): State<AppState>, Json(s): Json<crate::etsy::EtsySettings>) -> ApiResult<Value> {
    st.db.save_etsy_settings(s)?;
    Ok(Json(st.db.etsy_settings().public()))
}

async fn etsy_consent(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "url": crate::etsy::consent_url(&st.db)? })))
}

async fn etsy_connect(State(st): State<AppState>, Json(c): Json<EbayCode>) -> ApiResult<Value> {
    let (code, state) = crate::etsy::extract_code(&c.code).ok_or_else(|| bad("Kein Code gefunden – füge die ganze Adresse ein, auf der Etsy dich gelandet hat"))?;
    crate::etsy::connect(&st.db, &code, state.as_deref()).await?;
    Ok(Json(st.db.etsy_settings().public()))
}

#[derive(Deserialize)]
struct EtsyCallback {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error_description: String,
}

/// Etsy redirects here when the callback URL points at Layra itself.
async fn etsy_callback(State(st): State<AppState>, Query(q): Query<EtsyCallback>) -> Response {
    let result = if q.code.is_empty() {
        Err(if q.error_description.is_empty() { "Etsy hat keinen Code geschickt".to_string() } else { q.error_description })
    } else {
        crate::etsy::connect(&st.db, &q.code, Some(&q.state)).await
    };
    let msg = match result {
        Ok(()) => "ok".to_string(),
        Err(e) => e,
    };
    axum::response::Redirect::to(&format!("/#settings?etsy={}", crate::etsy::query_enc(&msg))).into_response()
}

async fn etsy_disconnect(State(st): State<AppState>) -> ApiResult<Value> {
    crate::etsy::disconnect(&st.db)?;
    Ok(Json(st.db.etsy_settings().public()))
}

async fn etsy_shop_data(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(crate::etsy::shop_data(&st.db).await?))
}

#[derive(Deserialize)]
struct TaxonomyQuery {
    #[serde(default)]
    q: String,
}

async fn etsy_taxonomy(State(st): State<AppState>, Query(q): Query<TaxonomyQuery>) -> ApiResult<Value> {
    Ok(Json(json!({ "results": crate::etsy::taxonomy(&st.db, &q.q).await? })))
}

async fn sync_etsy_orders(State(st): State<AppState>) -> ApiResult<Value> {
    let changed = crate::etsy_orders::sync(&st.db).await?;
    let products = crate::etsy_products::refresh_all(&st.db).await.unwrap_or(0);
    Ok(Json(json!({ "changed": changed, "products": products })))
}

async fn ship_order_etsy(State(st): State<AppState>, Path(id): Path<i64>, Json(s): Json<crate::etsy_orders::ShipInput>) -> ApiResult<Value> {
    Ok(Json(json!(crate::etsy_orders::ship(&st.db, id, &s).await?)))
}

async fn end_order_ebay(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!(crate::ebay::end_listing(&st.db, id).await?)))
}

async fn mail_quote(State(st): State<AppState>, Path(id): Path<i64>, Json(t): Json<MailText>) -> ApiResult<Value> {
    Ok(Json(json!(crate::quotes::send(&st.db, id, t).await?)))
}

#[derive(Deserialize)]
struct SendQuote {
    ebay: bool,
    /// Shipping method, 0 = picked up, left out = as it is.
    #[serde(default)]
    shipping_id: Option<i64>,
}

/// The quote with one click, with the text Layra writes.
async fn send_quote(State(st): State<AppState>, Path(id): Path<i64>, Json(q): Json<SendQuote>) -> ApiResult<Value> {
    Ok(Json(json!(crate::quotes::send_now(&st.db, id, q.ebay, q.shipping_id).await?)))
}

#[derive(Deserialize)]
struct MessageKind {
    kind: String,
    /// Quote only: the shipping method that was chosen for it.
    shipping_id: Option<i64>,
}

/// Suggested mail to the customer. A quote comes with the two lines about eBay, the text of the
/// first one is in the body.
async fn get_order_message(State(st): State<AppState>, Path(id): Path<i64>, Query(q): Query<MessageKind>) -> ApiResult<Value> {
    let o = st.db.order(id)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())?;
    let d = crate::quotes::draft(&st.db, &o, &q.kind, true, q.shipping_id)?;
    let en = o.language == "en";
    Ok(Json(json!({
        "to": o.customer_email, "subject": d.subject, "body": d.body,
        "listed_line": crate::mail::ebay_line(en, true), "later_line": crate::mail::ebay_line(en, false),
    })))
}

#[derive(Deserialize)]
struct OrderMessage {
    kind: String,
    #[serde(flatten)]
    text: MailText,
    /// false: refuse without telling the customer.
    #[serde(default = "yes")]
    mail: bool,
}

fn yes() -> bool {
    true
}

async fn post_order_message(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<OrderMessage>) -> ApiResult<Value> {
    crate::quotes::message(&st.db, id, &m.kind, m.text, m.mail).await?;
    Ok(Json(json!({ "ok": true })))
}

/// Suggested mail with an invoice.
async fn get_invoice_mail(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let inv = st.db.invoice(id)?.ok_or_else(|| "Rechnung nicht gefunden".to_string())?;
    let d = crate::invoice_mail::draft(&st.db, &inv)?;
    Ok(Json(json!({ "to": inv.customer_email, "subject": d.subject, "body": d.body })))
}

async fn mail_invoice(State(st): State<AppState>, Path(id): Path<i64>, Json(t): Json<MailText>) -> ApiResult<Value> {
    let inv = st.db.invoice(id)?.ok_or_else(|| "Rechnung nicht gefunden".to_string())?;
    let to = if t.to.trim().is_empty() { inv.customer_email.clone() } else { t.to.trim().to_string() };
    if to.is_empty() {
        return Err("Die Rechnung hat keine E-Mail-Adresse".to_string().into());
    }
    let m = crate::invoice_mail::with_pdf(&st.db, &inv, to, t.subject, t.body)?;
    crate::mail::send_logged(&st.db, inv.order_id, "rechnung", m).await?;
    st.db.invoice_mail_sent(&inv)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct CustomerMail {
    kind: String,
    /// false: not at all.
    send: bool,
}

/// Sends a waiting mail about the progress of an order right now, or drops it.
async fn put_customer_mail(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<CustomerMail>) -> ApiResult<Value> {
    crate::customer_mails::decide(&st.db, id, &m.kind, m.send)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct Parcel {
    carrier: String,
    tracking: String,
}

/// Carrier and tracking number of a parcel that was not sold on eBay or Etsy.
async fn put_parcel(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<Parcel>) -> ApiResult<Value> {
    st.db.set_order_parcel(id, &p.carrier, &p.tracking)?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod prints_tests {
    use super::*;

    fn print(db: &Db, name: &str, hours: f64, status: &str) -> i64 {
        let m = ManualJob { name: name.into(), hours, ..Default::default() };
        let id = db.create_manual_job(&m).unwrap();
        db.c().execute("UPDATE jobs SET status = ?2 WHERE id = ?1", crate::sql::params![id, status]).unwrap();
        id
    }

    fn put(db: &Db, order: i64, jobs: &[i64], how: PrintsAs) -> Result<(), String> {
        add_prints_to(db, order, &PrintsInput { job_ids: jobs.to_vec(), how, description: "Lampe".into() })
    }

    #[test]
    fn several_prints_pay_fee_and_shipping_once() {
        let db = Db::open_memory();
        let cost = |id: i64| cost_of(&db, &db.job(id).unwrap().unwrap(), 0.0, &db.settings()).total;
        let ebay = db.ebay_settings();
        let order = || db.create_order(&OrderInput { title: "Lampe".into(), ..Default::default() }).unwrap();
        let (a, b, c) = (print(&db, "Fuß", 4.0, "finished"), print(&db, "Schirm", 6.0, "finished"), print(&db, "Ring", 2.0, "failed"));

        // parts of one object: one position with the cost of all
        let one = order();
        put(&db, one, &[a, b, c], PrintsAs::One).unwrap();
        let items = db.items(one).unwrap();
        let all = cost(a) + cost(b) + cost(c);
        assert!(items.len() == 1 && all > 0.0 && (items[0].cost - all).abs() < 0.01, "{items:?} {all}");
        assert_eq!(db.order_prints(one).unwrap().len(), 3);
        let fee = db.order_fees(one, &ebay).unwrap().amount;
        assert_eq!(fee, ebay.estimate_fee(items[0].total()), "one fee on the sum");
        assert_eq!(db.order(one).unwrap().unwrap().status, "in_arbeit");

        // the price covers the fee once, on the price and the shipping
        let margin = 1.0 + db.settings().margin_pct / 100.0;
        let left = |o: i64| db.items(o).unwrap().iter().map(|i| i.total()).sum::<f64>() - db.order_fees(o, &ebay).unwrap().amount;
        assert!((left(one) - all * margin).abs() < 0.03, "{} {}", left(one), all * margin);

        // all or none
        let d = print(&db, "Haken", 1.0, "finished");
        let two = order();
        assert!(put(&db, two, &[d, a], PrintsAs::Link).unwrap_err().contains("schon in Auftrag"));
        assert!(put(&db, two, &[d, d], PrintsAs::Items).is_err() && put(&db, two, &[], PrintsAs::Link).is_err());
        assert_eq!(db.job_order(d).unwrap(), None);
        let e = print(&db, "Dose", 1.0, "running");
        assert!(put(&db, two, &[d, e], PrintsAs::Items).is_err());

        // each a position, still one fee
        db.c().execute("UPDATE jobs SET status = 'finished' WHERE id = ?1", crate::sql::params![e]).unwrap();
        put(&db, two, &[d, e], PrintsAs::Items).unwrap();
        let total: f64 = db.items(two).unwrap().iter().map(|i| i.total()).sum();
        assert_eq!((db.items(two).unwrap().len(), db.order_fees(two, &ebay).unwrap().amount), (2, ebay.estimate_fee(total)));

        assert!((left(two) - (cost(d) + cost(e)) * margin).abs() < 0.03, "{}", left(two));
        // one more later: no second fixed fee, what is there keeps its price
        let before = db.items(two).unwrap();
        let h = print(&db, "Griff", 8.0, "finished");
        add_item_to(&db, two, ItemInput { job_id: Some(h), ..Default::default() }).unwrap();
        assert!((left(two) - (cost(d) + cost(e) + cost(h)) * margin).abs() < 0.04, "{}", left(two));
        assert!(db.items(two).unwrap().iter().zip(&before).all(|(a, b)| a.unit_price == b.unit_price));
        // a price by hand stays, and without eBay nothing comes on top
        let own = order();
        let k = print(&db, "Knopf", 2.0, "finished");
        add_item_to(&db, own, ItemInput { job_id: Some(k), unit_price: 5.0, ..Default::default() }).unwrap();
        assert_eq!(db.items(own).unwrap()[0].unit_price, 5.0);
        crate::workflow::tick(&db, own, "kauf", true).unwrap();
        if db.order_fees(own, &ebay).is_none() {
            assert_eq!(order_price(&db, Some(own), 7.0).unwrap(), 7.0);
        } else {
            panic!("sold without eBay");
        }

        // only linked: the position gets the cost of all prints, its price stays
        let three = order();
        db.add_item(three, &ItemInput { description: "Regal".into(), unit_price: 30.0, cost: 1.0, ..Default::default() }).unwrap();
        let (f, g) = (print(&db, "Brett", 3.0, "finished"), print(&db, "Winkel", 5.0, "finished"));
        put(&db, three, &[f, g], PrintsAs::Link).unwrap();
        let i = &db.items(three).unwrap()[0];
        assert!(i.unit_price == 30.0 && (i.cost - cost(f) - cost(g)).abs() < 0.01, "{i:?}");
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;

    /// All of Layra behind a real address.
    async fn serve(db: &Arc<Db>) -> String {
        let st = AppState { db: db.clone(), live: Default::default(), meters_changed: Default::default(), proxies: Default::default() };
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, router(st).into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
        url
    }

    #[tokio::test]
    async fn a_shop_request_becomes_one_order() {
        let db = Arc::new(Db::open_memory());
        let url = serve(&db).await;
        let (_, token) = db.create_api_token("Shop", "shop").unwrap();
        let http = reqwest::Client::new();
        let send = |reference: &str, code: &str| {
            let data = json!({
                "reference": reference, "language": "de", "customer": { "name": "Max Muster", "email": "max@example.org" }, "discount_code": code, "confirmed": true,
                "item": { "file_name": "halter.stl", "material": "PLA", "color": "Rot", "quality": "standard", "quantity": 2, "volume_mm3": 20000.0, "area_mm2": 9000.0, "size_mm": [40, 30, 20] },
            });
            let form = reqwest::multipart::Form::new().text("data", data.to_string()).part("stl", reqwest::multipart::Part::bytes(b"solid x".to_vec()).file_name("halter.stl"));
            let r = http.post(format!("{url}/api/shop/requests")).bearer_auth(&token).multipart(form).send();
            async move { r.await.unwrap().json::<Value>().await.unwrap() }
        };
        let first = send("PL-20261229-ABCDE", "WEG").await;
        assert_eq!(first["discount_error"]["code"], "WEG", "{first}");
        let again = send("PL-20261229-ABCDE", "WEG").await;
        assert_eq!((&again["order_id"], &again["known"]), (&first["order_id"], &json!(true)), "the answer to the first one was lost");
        let id = first["order_id"].as_i64().unwrap();
        let o = db.order(id).unwrap().unwrap();
        assert!(o.note.contains("Rabattcode WEG nicht angewendet"), "{}", o.note);
        assert_eq!((db.orders().unwrap().len(), db.files(id).unwrap().len(), db.items(id).unwrap()[0].quantity), (1, 1, 2.0));
        assert_ne!(send("PL-20261229-FGHIJ", "").await["order_id"], first["order_id"]);

        // the customer of a late request only knows the number of the shop
        let status = |number: &str, email: &str| {
            let r = http.get(format!("{url}/api/shop/requests/{number}?email={email}")).bearer_auth(&token).send();
            async move { let r = r.await.unwrap(); (r.status().as_u16(), r.json::<Value>().await.unwrap()) }
        };
        let (code, v) = status("PL-20261229-ABCDE", "max@example.org").await;
        assert_eq!((code, &v["number"]), (200, &first["number"]));
        assert_eq!(status("PL-20261229-ABCDE", "other@example.org").await.0, 404);
        assert_eq!(status("PL-20261229-XXXXX", "max@example.org").await.0, 404);
        assert_eq!(http.get(format!("{url}/api/orders")).bearer_auth(&token).send().await.unwrap().status(), 403, "the shop sees no orders");
    }

    /// The dialog of an article saves it in several steps. eBay is asked once, with the last one.
    #[tokio::test]
    async fn several_files_make_one_order() {
        let db = Arc::new(Db::open_memory());
        db.create_shipping_method(&crate::shipping::ShippingInput { name: "DHL Päckchen S".into(), price: 4.49, ..Default::default() }).unwrap();
        db.create_shipping_method(&crate::shipping::ShippingInput { name: "DHL Paket 5 kg".into(), price: 7.69, ..Default::default() }).unwrap();
        let url = serve(&db).await;
        let (_, token) = db.create_api_token("Shop", "shop").unwrap();
        let http = reqwest::Client::new();
        let part = |name: &str, height: f64, quantity: u32| json!({ "file_name": name, "material": "PLA", "color": "Rot", "quality": "standard", "quantity": quantity, "volume_mm3": 20000.0, "area_mm2": 9000.0, "size_mm": [80, 80, height] });
        let price = |items: Value| {
            let r = http.post(format!("{url}/api/shop/estimate")).bearer_auth(&token).json(&json!({ "items": items })).send();
            async move { r.await.unwrap().json::<Value>().await.unwrap() }
        };
        // each of them fits the small parcel, both side by side, too, but not twenty of one
        let two = json!([part("halter.stl", 25.0, 2), part("deckel.stl", 20.0, 1)]);
        let e = price(two.clone()).await;
        assert_eq!((&e["shipping"], e["items"].as_array().unwrap().len()), (&json!(4.49), 2), "{e}");
        assert_eq!(price(json!([part("halter.stl", 25.0, 2), part("deckel.stl", 20.0, 20)])).await["shipping"], 7.69);
        assert!(e["items"][0].get("cost_per_piece").is_none());
        assert!(price(json!(vec![part("a.stl", 9.0, 1); 11])).await["error"].is_string());

        let send = |files: &'static [&'static str]| {
            let data = json!({ "reference": "PL-1", "language": "de", "customer": { "name": "Max", "email": "max@example.org" }, "items": two });
            let form = files.iter().enumerate().fold(reqwest::multipart::Form::new().text("data", data.to_string()), |f, (i, n)| {
                f.part(format!("file{i}"), reqwest::multipart::Part::bytes(b"solid x".to_vec()).file_name(*n))
            });
            let r = http.post(format!("{url}/api/shop/requests")).bearer_auth(&token).multipart(form).send();
            async move { r.await.unwrap().json::<Value>().await.unwrap() }
        };
        assert!(send(&["halter.stl"]).await["error"].is_string(), "a file is missing");
        let made = send(&["halter.stl", "deckel.stl"]).await;
        let id = made["order_id"].as_i64().unwrap_or_else(|| panic!("{made}"));
        assert_eq!((&made["estimate"]["low"], &made["estimate"]["shipping"]), (&e["low"], &e["shipping"]));
        assert_eq!(db.order(id).unwrap().unwrap().title, "Anfrage: halter und 1 weiteres Teil");
        assert_eq!(db.files(id).unwrap().len(), 2);
        let items = db.items(id).unwrap();
        let (ship, goods): (Vec<_>, Vec<_>) = items.iter().partition(|i| crate::discounts::is_shipping(&i.description));
        assert_eq!((ship.len(), ship[0].unit_price, goods[0].quantity, goods[1].quantity), (1, 4.49, 2.0, 1.0));
        assert!(goods[1].description.starts_with("3D-Druck: deckel\nPLA, Rot, Qualität Standard\nca. 80 × 80 × 20 mm"));
        assert!((goods.iter().map(|i| i.total()).sum::<f64>() - e["price"].as_f64().unwrap()).abs() < 0.03);
        // the step is done when every part has its print file
        let sliced = || crate::workflow::flow(&db, &db.order(id).unwrap().unwrap()).unwrap().steps.iter().any(|s| s.key == "slicen" && s.state == crate::workflow::State::Done);
        for (i, done) in goods.iter().zip([false, true]) {
            db.save_item_calc(i.id, crate::item_calc::ItemCalc { edited: true, ..db.item_calc(i.id).unwrap().unwrap() }).unwrap();
            assert_eq!(sliced(), done);
        }
    }

    #[tokio::test]
    async fn an_article_goes_to_ebay_once() {
        let db = Arc::new(Db::open_memory());
        let url = serve(&db).await;
        let (_, token) = db.create_api_token("Test", "admin").unwrap();
        let http = reqwest::Client::new();
        let id = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, stock: Some(3), ..Default::default() }).unwrap();
        db.set_ebay_product(id, &crate::ebay_products::EbayProductInput { enabled: true, ..Default::default() }).unwrap();
        let put = |path: &str, body: Value| {
            let r = http.put(format!("{url}/api/products/{id}{path}")).bearer_auth(&token).json(&body).send();
            async move { r.await.unwrap().json::<Value>().await.unwrap() }
        };
        let waiting = || db.c().query_row("SELECT waiting FROM ebay_products", [], |r| r.get::<_, i64>(0)).unwrap();
        // sold while the dialog was open: the stock nobody touched is not sent
        db.adjust_product_stock(id, -1, &crate::inventory::Move::new("verkauf")).unwrap();
        let r = put("?later=true", json!({ "name": "Vase groß", "price": 10.0, "stock": null })).await;
        assert!(r["ok"] == true && r["ebay_error"].is_null(), "{r}");
        let p = db.product(id).unwrap().unwrap();
        assert_eq!((p.name.as_str(), p.stock, waiting()), ("Vase groß", 2, 1));
        let v = put("/variants?later=true", json!({ "attrs": "Farbe", "variants": [{ "values": ["Rot"], "stock": 4 }] })).await;
        db.set_variant_stock(v["variants"][0]["id"].as_i64().unwrap(), 1, &crate::inventory::Move::new("verkauf")).unwrap();
        let v = put("/variants", json!({ "attrs": "Farbe", "variants": [{ "id": v["variants"][0]["id"], "values": ["Rot"], "stock": null }] })).await;
        assert_eq!((v["variants"][0]["stock"].as_i64(), waiting()), (Some(1), 3), "{v}");
        // the last step asks eBay, which is not connected here
        let r = put("", json!({ "name": "Vase groß", "price": 10.0 })).await;
        assert!(r["ebay_error"].is_string(), "{r}");
        assert_eq!(waiting(), 4, "nothing of it has arrived");
    }

    #[tokio::test]
    async fn pages_get_only_the_prints_they_show() {
        let db = Arc::new(Db::open_memory());
        let url = serve(&db).await;
        let (_, token) = db.create_api_token("Test", "admin").unwrap();
        let model = db.add_model(&Default::default(), "vase.stl", "model/stl", b"solid x", b"").unwrap();
        let print = |name: &str, date: Option<&str>, model_id, private| {
            let filaments = vec![crate::db::ManualFilament { grams: 100.0, price_per_kg: 20.0, ..Default::default() }];
            db.create_manual_job(&ManualJob { name: name.into(), date: date.map(String::from), model_id, private, filaments, ..Default::default() }).unwrap()
        };
        print("alt", Some("2026-01-15"), Some(model), false);
        print("privat", None, None, true);
        let (stored, sold) = (print("archiv", None, None, false), print("verkauft", None, None, false));
        print("neu", None, Some(model), false);
        db.set_jobs_archived(&[stored], true).unwrap();
        let order = db.create_order(&OrderInput { title: "Vase".into(), ..Default::default() }).unwrap();
        db.add_item(order, &ItemInput { job_id: Some(sold), ..Default::default() }).unwrap();

        let http = reqwest::Client::new();
        let get = |path: String| {
            let r = http.get(format!("{url}/api/{path}")).bearer_auth(&token).send();
            async move { r.await.unwrap().json::<Value>().await.unwrap() }
        };
        for (query, want) in [
            ("limit=200".to_string(), "neu verkauft archiv privat alt"),
            ("limit=2".into(), "neu verkauft"),
            ("archived=true".into(), "archiv"),
            ("archived=false".into(), "neu verkauft privat alt"),
            (format!("model={model}"), "neu alt"),
            ("free=true".into(), "neu alt"),
            ("free=true&limit=1".into(), "neu"),
        ] {
            let v = get(format!("jobs?{query}")).await;
            let names: Vec<&str> = v["jobs"].as_array().unwrap().iter().map(|j| j["filename"].as_str().unwrap()).collect();
            assert_eq!(names.join(" "), want, "{query}");
        }
        // started this month and not private
        let v = get("overview".into()).await;
        assert_eq!((&v["month"]["prints"], &v["month"]["cost"]), (&json!(3), &json!(6.0)), "{v}");
        assert!(get("todo".into()).await["version"].is_string(), "tells an open page about an update");
    }
}

#[cfg(test)]
mod slice_tests {
    use super::*;
    use crate::slicer::tests::ORCA;

    fn request(db: &Db) -> i64 {
        let o = OrderInput { title: "Anfrage: Halter".into(), customer_name: "Max".into(), customer_email: "max@example.org".into(), ..Default::default() };
        db.create_request(&o, "shop", "r1", "", "de").unwrap()
    }

    async fn upload(db: &Arc<Db>, order: i64, names: &[&str]) -> Value {
        let ids: Vec<i64> = names.iter().map(|n| db.add_file(order, n, "text/plain", ORCA.as_bytes()).unwrap()).collect();
        let files = sliced_files(db, order, &ids).await.unwrap_or_else(|e| panic!("{}", e.1));
        assert_eq!(files.len(), names.len());
        assert!(db.files(order).unwrap().iter().filter(|f| ids.contains(&f.id)).all(|f| f.sliced.is_some()), "kept with the file");
        take_slices(db, order, &files).await.unwrap_or_else(|e| panic!("{}", e.1))
    }

    #[test]
    fn shop_price_counts_the_heater() {
        let db = Db::open_memory();
        let price = |material: &str| {
            let r = crate::shop::EstimateRequest { volume_mm3: 200_000.0, area_mm2: 24_000.0, size_mm: [60.0; 3], material: material.into(), quantity: 1, ..Default::default() };
            run_estimate(&db, &r).unwrap()
        };
        let printer = |heater_w| db.update_printer("u1", "U1", None, heater_w, &MeterConfig::default(), &MeterConfig::default()).unwrap();
        printer(None);
        assert_eq!(price("PLA").shipping, None, "no shipping method yet");
        db.create_shipping_method(&crate::shipping::ShippingInput { name: "DHL Päckchen M".into(), price: 5.19, ..Default::default() }).unwrap();
        assert_eq!(price("PLA").shipping, Some(5.19));
        let (abs, pla) = (price("ABS"), price("PLA"));
        assert!(crate::workflow::todo(&db).unwrap().is_empty(), "no ABS on the shelf");
        db.create_spools(&SpoolInput { material: "ABS".into(), initial_g: 1000.0, price: 20.0, ..SpoolInput::default() }).unwrap();
        assert_eq!(crate::workflow::todo(&db).unwrap()[0].key, "heizung");
        printer(Some(300.0));
        assert!(crate::workflow::todo(&db).unwrap().is_empty());
        let hot = price("ABS");
        assert!(hot.cost_per_piece > abs.cost_per_piece, "{hot:?} {abs:?}");
        assert_eq!(crate::item_calc::compute(&db, &hot.calc.unwrap()).heater_w, 300.0, "the order calculates the same");
        assert_eq!(price("PLA").cost_per_piece, pla.cost_per_piece);
        // a print without a spool: the file name tells the material
        let id = db.create_job("u1", "box_ABS_1h.gcode", Some(0)).unwrap();
        let c = crate::item_calc::from_job(&db, &db.job(id).unwrap().unwrap(), 1).unwrap();
        assert_eq!((c.material.as_str(), crate::item_calc::compute(&db, &c).heater_w), ("ABS", 300.0));
    }

    #[tokio::test]
    async fn sliced_file_gives_time_material_and_price() {
        let db = Arc::new(Db::open_memory());
        let id = request(&db);
        let item = db.add_item(id, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(1.0), unit_price: 15.0, cost: 4.0, ..Default::default() }).unwrap();
        let estimate = crate::item_calc::ItemCalc { source: "shop".into(), hours: 9.0, color_fee: 0.5, min_price: 5.0, per_piece_sale: false, ..Default::default() };
        db.save_item_calc(item, estimate).unwrap();
        let v = upload(&db, id, &["Halter_PLA_1h9m.gcode"]).await;
        assert_eq!((v["item_id"].as_i64(), v["created"].as_bool(), v["price_old"].as_f64()), (Some(item), Some(false), Some(15.0)));
        let c = db.item_calc(item).unwrap().unwrap();
        assert!((c.hours - 4166.0 / 3600.0).abs() < 1e-9 && c.edited);
        assert_eq!((c.source.as_str(), c.color_fee, c.min_price), ("shop", 0.5, 5.0), "what the shop agreed on stays");
        assert!(c.note.contains("Halter_PLA_1h9m.gcode"));
        let i = &db.items(id).unwrap()[0];
        assert_eq!((i.unit_price, i.cost), (c.result.as_ref().unwrap().price_per_piece, crate::orders::round2(c.result.unwrap().cost_per_piece)));
        assert_eq!(v["price"].as_f64(), Some(i.unit_price));
        assert!(v["shortage"].as_str().unwrap().contains("nicht im Lager"));

        // the customer has the quote: only the cost changes
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        db.update_item(item, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(1.0), unit_price: 20.0, cost: 1.0, ..Default::default() }).unwrap();
        // two plates in one go are added up
        let v = upload(&db, id, &["Halter_a.gcode", "Halter_b.gcode"]).await;
        assert_eq!((v["price_kept"].as_bool(), v["price"].as_f64()), (Some(true), Some(20.0)));
        assert!((db.item_calc(item).unwrap().unwrap().hours - 2.0 * 4166.0 / 3600.0).abs() < 1e-9);
        assert_ne!(db.items(id).unwrap()[0].cost, 1.0);
    }

    #[tokio::test]
    async fn sliced_file_makes_or_asks_for_the_position() {
        let db = Arc::new(Db::open_memory());
        let id = db.create_order(&OrderInput { title: "Halter".into(), customer_name: "Max".into(), ..Default::default() }).unwrap();
        let v = upload(&db, id, &["Halter_V2_PLA_1h9m.gcode"]).await;
        assert_eq!(v["created"], json!(true));
        let i = db.items(id).unwrap().remove(0);
        assert!(i.description.starts_with("3D-Druck: Halter V2\nPLA"), "{}", i.description);
        assert_eq!((i.quantity, i.unit_price > 0.0), (2.0, true), "two pieces are on the plate");
        // a second part: the name decides, else the owner
        let lid = db.add_item(id, &ItemInput { description: "3D-Druck: Deckel".into(), unit_price: 1.0, ..Default::default() }).unwrap();
        assert_eq!(upload(&db, id, &["Deckel.gcode"]).await["item_id"], json!(lid));
        let v = upload(&db, id, &["Platte 1.gcode"]).await;
        assert_eq!(v["choose"].as_array().unwrap().len(), 2);
        // files of both in one go
        db.save_item_calc(lid, Default::default()).unwrap();
        assert_eq!(upload(&db, id, &["Halter V2.gcode", "Deckel.gcode"]).await["positions"], json!(2));
        assert_eq!(db.item_calc(lid).unwrap().unwrap().files, ["Deckel.gcode"]);
        // one name says nothing: the owner chooses for each file, nothing is taken over yet
        let v = upload(&db, id, &["Deckel neu.gcode", "Platte 1.gcode"]).await;
        assert_eq!((v["choose"].as_array().unwrap().len(), v["parts"][1]["item_id"].clone(), v["parts"][1]["file"].clone()), (2, Value::Null, json!("Platte 1.gcode")));
        assert_eq!(db.item_calc(lid).unwrap().unwrap().files, ["Deckel.gcode"]);
        // a project that was not sliced says nothing
        let raw = db.add_file(id, "Halter.stl", "model/stl", b"solid x").unwrap();
        assert!(sliced_files(&db, id, &[raw]).await.is_ok_and(|f| f.is_empty()));
        let other = request(&db);
        assert!(sliced_files(&db, other, &[raw]).await.is_err(), "file of another order");
    }
}
