//! Automatic backups (Einstellungen → Backups).
//!
//! A backup is one ZIP file `layra-backup-YYYYMMDD-HHMMSS.zip` with
//! - `layra.db`: a consistent copy of the whole database (`VACUUM INTO`), i.e. orders,
//!   invoices, customers, articles with pictures, shop uploads, settings, users;
//! - `rechnungen/<Jahr>/Rechnung-<Nr>.pdf`: every invoice as PDF plus `rechnungen.csv`,
//!   readable without Layra (retention duty for invoices);
//! - `info.json` and `LIESMICH.txt`.
//!
//! Backups go to a folder on the server (default: `backups` next to the database) and,
//! if set up, are also copied to a WebDAV folder (Nextcloud, Hetzner Storage Box, NAS …)
//! so they survive a dead server. Old backups are pruned: the newest `keep` plus the
//! newest of each of the last `keep_months` months.

use crate::db::{Db, DbResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const PREFIX: &str = "layra-backup-";
const SETTINGS_KEY: &str = "backup";
const STATE_KEY: &str = "backup_state";
/// Copy of the database on its way into the ZIP file.
const TMP_DB: &str = ".layra-backup.tmp.db";
/// Database out of a backup that is being restored.
const RESTORE_DB: &str = ".layra-restore.tmp.db";
/// After a failed run, try again after this long (or the interval, if shorter).
const RETRY_SECS: i64 = 3600;
/// Path of the database file, set once at start-up.
static DB_PATH: OnceLock<PathBuf> = OnceLock::new();
/// Only one backup or restore at a time.
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn init(db_path: &str) {
    let _ = DB_PATH.set(PathBuf::from(db_path));
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BackupSettings {
    pub enabled: bool,
    /// Hours between two automatic backups (1 … 168).
    pub interval_hours: u32,
    /// Always keep this many newest backups.
    pub keep: u32,
    /// Additionally keep the newest backup of each of the last … months.
    pub keep_months: u32,
    /// Folder for the backups, empty = `backups` next to the database.
    pub dir: String,
    /// WebDAV folder URL for an off-server copy, empty = off.
    pub webdav_url: String,
    pub webdav_user: String,
    pub webdav_password: String,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_hours: 24,
            keep: 14,
            keep_months: 12,
            dir: String::new(),
            webdav_url: String::new(),
            webdav_user: String::new(),
            webdav_password: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BackupState {
    pub last_attempt: String,
    pub last_ok: String,
    pub last_file: String,
    pub last_size: u64,
    /// Error of the last run, empty if it worked.
    pub last_error: String,
    pub remote_ok: String,
    pub remote_error: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct BackupFile {
    pub name: String,
    pub size: u64,
    /// RFC 3339 (local time of the server, from the file name).
    pub created: String,
}

impl Db {
    pub fn backup_settings(&self) -> BackupSettings {
        self.setting_json(SETTINGS_KEY).unwrap_or_default()
    }

    pub fn save_backup_settings(&self, s: &BackupSettings) -> DbResult<()> {
        self.set_setting(SETTINGS_KEY, &serde_json::to_string(s).map_err(|e| e.to_string())?)
    }

    pub fn backup_state(&self) -> BackupState {
        self.setting_json(STATE_KEY).unwrap_or_default()
    }

    fn save_backup_state(&self, s: &BackupState) {
        if let Ok(v) = serde_json::to_string(s) {
            let _ = self.set_setting(STATE_KEY, &v);
        }
    }

    /// Consistent copy of the whole database into a new file, over a connection of its own:
    /// Layra goes on working meanwhile.
    /// With PostgreSQL the data is copied into a new SQLite file, so a backup always holds
    /// a `layra.db` that works with either database.
    fn snapshot(&self, to: &Path) -> DbResult<()> {
        let _ = std::fs::remove_file(to);
        private_file(to).map_err(|e| format!("{} lässt sich nicht anlegen: {e}", to.display()))?;
        let failed = |e: crate::sql::Error| format!("Datenbank-Kopie fehlgeschlagen: {e}");
        let copy = |c: &crate::sql::Conn| {
            if !c.is_postgres() {
                return c.execute("VACUUM INTO ?1", crate::sql::params![to.to_string_lossy().to_string()]).map(|_| ()).map_err(failed);
            }
            let mut dst = crate::sql::Conn::open_sqlite(&to.to_string_lossy()).map_err(failed)?;
            // the file is only a step on the way into the ZIP: a crash leaves nothing to rescue
            dst.execute_batch("PRAGMA journal_mode = MEMORY; PRAGMA synchronous = OFF").map_err(failed)?;
            Db::prepare(&dst)?;
            // everything as it is at this moment, whatever is saved in the meantime
            c.execute_batch("BEGIN").map_err(failed)?;
            c.execute_batch("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").map_err(failed)?;
            crate::sql::copy_all(c, &mut dst).map_err(failed)?;
            c.execute_batch("COMMIT").map_err(failed)
        };
        match self.second().map_err(failed)? {
            Some(c) => copy(&c),
            None => copy(&self.c()),
        }
    }

    /// Replaces the whole database with the one in `from` and brings it up to this version.
    fn restore_from(&self, from: &Path) -> DbResult<()> {
        let mut c = self.c();
        match c.sqlite_mut() {
            Some(raw) => {
                raw.restore(rusqlite::MAIN_DB, from, None::<fn(rusqlite::backup::Progress)>)
                    .map_err(|e| format!("Wiederherstellen fehlgeschlagen: {e}"))?;
                Db::prepare(&c)
            }
            None => {
                // bring the backup up to this version first, then copy it into PostgreSQL
                let src = crate::sql::Conn::open_sqlite(&from.to_string_lossy()).map_err(|e| e.to_string())?;
                Db::prepare(&src)?;
                crate::sql::copy_all(&src, &mut c).map_err(|e| format!("Wiederherstellen fehlgeschlagen: {e}"))?;
                Ok(())
            }
        }
    }
}

/// The backup folder.
pub fn dir(s: &BackupSettings) -> PathBuf {
    if !s.dir.trim().is_empty() {
        return PathBuf::from(s.dir.trim());
    }
    match DB_PATH.get() {
        Some(p) => p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).join("backups"),
        None => std::env::temp_dir().join("layra-backups"),
    }
}

/// Only names Layra made itself, so a request can never reach other files.
pub fn valid_name(name: &str) -> bool {
    name.starts_with(PREFIX)
        && name.ends_with(".zip")
        && name.len() < 100
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && !name.contains("..")
}

/// "20261208-064500" from the file name.
fn stamp(name: &str) -> &str {
    name.get(PREFIX.len()..PREFIX.len() + 15).unwrap_or("")
}

fn created_of(name: &str) -> String {
    use chrono::TimeZone;
    chrono::NaiveDateTime::parse_from_str(stamp(name), "%Y%m%d-%H%M%S")
        .ok()
        .and_then(|t| chrono::Local.from_local_datetime(&t).earliest())
        .map(|t| t.to_rfc3339())
        .unwrap_or_default()
}

/// Backups in the folder, newest first.
pub fn list(s: &BackupSettings) -> Vec<BackupFile> {
    let mut out: Vec<BackupFile> = std::fs::read_dir(dir(s))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let meta = e.metadata().ok()?;
                    (valid_name(&name) && meta.is_file()).then(|| BackupFile { created: created_of(&name), size: meta.len(), name })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| (stamp(&b.name), &b.name).cmp(&(stamp(&a.name), &a.name)));
    out
}

/// Names to delete: everything but the newest `keep` and the newest of each of the last
/// `keep_months` months.
fn to_prune(files: &[BackupFile], keep: u32, keep_months: u32) -> Vec<String> {
    let mut months: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let month = stamp(&f.name).get(..6).unwrap_or("");
        let mut kept = i < keep.max(1) as usize;
        if !months.contains(&month) {
            months.push(month);
            kept |= months.len() <= keep_months as usize;
        }
        if !kept {
            out.push(f.name.clone());
        }
    }
    out
}

fn prune(s: &BackupSettings) -> Vec<String> {
    let d = dir(s);
    to_prune(&list(s), s.keep, s.keep_months)
        .into_iter()
        .filter(|n| std::fs::remove_file(d.join(n)).is_ok())
        .collect()
}

const README: &str = "Layra-Backup\r\n============\r\n\r\n\
layra.db      Komplette Layra-Datenbank (Aufträge, Rechnungen, Kunden, Artikel mit Bildern,\r\n\
              Shop-Dateien, Einstellungen, Benutzer). Wiederherstellen: in Layra unter\r\n\
              Einstellungen > Backups > \"Backup einspielen\" diese ZIP-Datei hochladen.\r\n\
rechnungen/   Alle Rechnungen als PDF, nach Jahr sortiert, und rechnungen.csv als Liste.\r\n\
              Die PDFs sind auch ohne Layra lesbar.\r\n\
info.json     Zeitpunkt und Layra-Version des Backups.\r\n\r\n\
Das Backup enthält Kundendaten und Zugangsdaten (z. B. eBay, E-Mail). Bitte sicher aufbewahren.\r\n";

/// A new file that other users of the machine can't read: it has customer data and logins.
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o640);
    o.open(path)
}

/// Files of a backup that never got finished, because Layra was stopped meanwhile.
fn remove_unfinished(dir: &Path) {
    let old = |name: &str| (name.starts_with(&format!(".{PREFIX}")) && name.ends_with(".part")) || name.starts_with(TMP_DB);
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_name().to_str().is_some_and(old)) {
        let _ = std::fs::remove_file(e.path());
    }
}

/// Writes one backup file and returns it. `kind` ends up in the name ("" for automatic ones).
pub fn create(db: &Db, kind: &str) -> Result<BackupFile, String> {
    let s = db.backup_settings();
    let d = dir(&s);
    std::fs::create_dir_all(&d).map_err(|e| format!("Backup-Ordner {} lässt sich nicht anlegen: {e}", d.display()))?;
    remove_unfinished(&d);
    let r = write_zip(db, kind, &d);
    remove_unfinished(&d);
    r
}

fn write_zip(db: &Db, kind: &str, d: &Path) -> Result<BackupFile, String> {
    let now = chrono::Local::now();
    let base = format!("{PREFIX}{}{}", now.format("%Y%m%d-%H%M%S"), if kind.is_empty() { String::new() } else { format!("-{kind}") });
    let mut name = format!("{base}.zip");
    let mut n = 2;
    while d.join(&name).exists() {
        name = format!("{base}-{n}.zip");
        n += 1;
    }
    let part = d.join(format!(".{name}.part"));
    let failed = |e: std::io::Error| format!("Backup lässt sich nicht schreiben ({}): {e}", d.display());
    let mut z = crate::zip::Writer::to(std::io::BufWriter::new(private_file(&part).map_err(failed)?), now.naive_local());

    let tmp = d.join(TMP_DB);
    db.snapshot(&tmp)?;
    z.add_from("layra.db", std::fs::File::open(&tmp).map_err(failed)?)?;
    let _ = std::fs::remove_file(&tmp);
    let invoices = db.invoices()?;
    let company = db.company();
    let logo = db.logo();
    for inv in &invoices {
        let pdf = crate::invoice::render(inv, &company, logo.as_deref())
            .map_err(|e| format!("Rechnung {}: {e}", inv.number))?;
        let file: String = inv.number.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
        z.add(&format!("rechnungen/{}/Rechnung-{file}.pdf", inv.date.get(..4).unwrap_or("ohne-Datum")), &pdf)?;
    }
    z.add("rechnungen/rechnungen.csv", crate::invoice::csv(&invoices).as_bytes())?;
    let info = serde_json::json!({
        "app": "Layra",
        "version": env!("CARGO_PKG_VERSION"),
        "created": now.to_rfc3339(),
        "invoices": invoices.len(),
        "kind": if kind.is_empty() { "automatisch" } else { kind },
    });
    z.add("info.json", serde_json::to_string_pretty(&info).unwrap_or_default().as_bytes())?;
    z.add("LIESMICH.txt", README.as_bytes())?;
    // it only gets its name once all of it is on the disk, also if the power fails right now
    let file = z.close()?.into_inner().map_err(|e| failed(e.into_error()))?;
    file.sync_all().map_err(failed)?;
    let size = file.metadata().map_err(failed)?.len();
    std::fs::rename(&part, d.join(&name)).map_err(failed)?;
    Ok(BackupFile { created: created_of(&name), size, name })
}

fn webdav_file(s: &BackupSettings, name: &str) -> String {
    format!("{}/{name}", s.webdav_url.trim().trim_end_matches('/'))
}

/// Ten minutes, and more if there is so much to send that a slow line takes longer.
fn client(size: u64) -> reqwest::Client {
    let time = Duration::from_secs(600 + size / 200_000);
    reqwest::Client::builder().timeout(time).connect_timeout(Duration::from_secs(10)).build().unwrap_or_default()
}

/// Copies a backup to the WebDAV folder and deletes the pruned ones there.
async fn upload(s: &BackupSettings, file: &Path, name: &str, pruned: &[String]) -> Result<(), String> {
    let c = client(file.metadata().map_err(|e| e.to_string())?.len());
    let put = || async {
        let body = crate::file_body::FileBody::open(file).map_err(|e| e.to_string())?;
        let r = c.put(webdav_file(s, name)).basic_auth(&s.webdav_user, Some(&s.webdav_password)).body(reqwest::Body::wrap(body)).send().await;
        r.map_err(|e| format!("WebDAV nicht erreichbar: {e}"))
    };
    let mut r = put().await?;
    if matches!(r.status().as_u16(), 404 | 409) {
        // folder missing: create it once
        let dir = s.webdav_url.trim().trim_end_matches('/').to_string() + "/";
        let m = reqwest::Method::from_bytes(b"MKCOL").expect("method");
        let _ = c.request(m, dir).basic_auth(&s.webdav_user, Some(&s.webdav_password)).send().await;
        r = put().await?;
    }
    match r.status().as_u16() {
        200..=299 => {}
        401 | 403 => return Err("WebDAV: Benutzer oder Passwort falsch (oder keine Schreibrechte)".into()),
        code => return Err(format!("WebDAV antwortet mit HTTP {code}")),
    }
    for old in pruned {
        let _ = c.delete(webdav_file(s, old)).basic_auth(&s.webdav_user, Some(&s.webdav_password)).send().await;
    }
    Ok(())
}

/// Makes a backup now, prunes old ones and copies it off-server. Records the outcome.
pub async fn run(db: Arc<Db>, kind: &'static str) -> Result<BackupFile, String> {
    let _guard = RUNNING.lock().await;
    let mut state = db.backup_state();
    state.last_attempt = crate::db::now();
    let d2 = db.clone();
    let made = tokio::task::spawn_blocking(move || {
        // left from a restore that was cut off
        let _ = std::fs::remove_file(dir(&d2.backup_settings()).join(RESTORE_DB));
        let f = create(&d2, kind)?;
        let pruned = prune(&d2.backup_settings());
        Ok::<_, String>((f, pruned))
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    let (file, pruned) = match made {
        Ok(x) => x,
        Err(e) => {
            tracing::error!("Backup fehlgeschlagen: {e}");
            state.last_error = e.clone();
            db.save_backup_state(&state);
            return Err(e);
        }
    };
    tracing::info!("Backup {} geschrieben ({} kB)", file.name, file.size / 1024);
    state.last_ok = state.last_attempt.clone();
    state.last_file = file.name.clone();
    state.last_size = file.size;
    state.last_error.clear();
    let s = db.backup_settings();
    if s.webdav_url.trim().is_empty() {
        state.remote_error.clear();
    } else {
        match upload(&s, &dir(&s).join(&file.name), &file.name, &pruned).await {
            Ok(()) => {
                state.remote_ok = crate::db::now();
                state.remote_error.clear();
            }
            Err(e) => {
                tracing::warn!("Backup-Kopie per WebDAV fehlgeschlagen: {e}");
                state.remote_error = e;
            }
        }
    }
    db.save_backup_state(&state);
    Ok(file)
}

/// Checks the WebDAV access with a small test file (written and deleted again).
pub async fn test_webdav(s: &BackupSettings) -> Result<(), String> {
    if s.webdav_url.trim().is_empty() {
        return Err("Keine WebDAV-Adresse eingetragen".into());
    }
    let tmp = std::env::temp_dir().join(format!("layra-webdav-test-{}.txt", std::process::id()));
    std::fs::write(&tmp, b"Layra WebDAV-Test").map_err(|e| e.to_string())?;
    let name = "layra-verbindungstest.txt";
    let r = upload(s, &tmp, name, &[name.to_string()]).await;
    let _ = std::fs::remove_file(&tmp);
    r
}

/// Keeps an uploaded backup in the backup folder until it is restored. The file has no name, so it is
/// gone with its last user, also if Layra is stopped meanwhile.
pub async fn receive(db: &Db, mut body: axum::body::Body) -> Result<std::fs::File, String> {
    use axum::body::HttpBody;
    use std::io::Write;
    let folder = dir(&db.backup_settings());
    let (to, mut pieces) = tokio::sync::mpsc::channel::<bytes::Bytes>(4);
    let file = tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&folder)?;
        let path = folder.join(format!(".{PREFIX}{}.part", chrono::Utc::now().timestamp_micros()));
        let mut file = private_file(&path)?;
        let _ = std::fs::remove_file(&path);
        while let Some(p) = pieces.blocking_recv() {
            file.write_all(&p)?;
        }
        Ok::<_, std::io::Error>(file)
    });
    let mut broken = None;
    while let Some(piece) = std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await {
        let sent = match piece.map(|p| p.into_data()) {
            Ok(Ok(p)) => to.send(p).await.is_ok(),
            Ok(Err(_)) => true,
            Err(e) => {
                broken = Some(format!("Das Backup kam nicht ganz an: {e}"));
                false
            }
        };
        if !sent {
            break; // else the file could not be written, and says why
        }
    }
    drop(to);
    let file = file.await.map_err(|e| e.to_string())?.map_err(|e| format!("Das Backup lässt sich nicht ablegen: {e}"))?;
    broken.map_or(Ok(file), Err)
}

/// Restores a backup ZIP. Makes a backup of the current state first and returns its name.
/// Backup settings and status of this server are kept.
pub async fn restore(db: Arc<Db>, zip: impl std::io::Read + std::io::Seek + Send + 'static) -> Result<String, String> {
    let _guard = RUNNING.lock().await;
    tokio::task::spawn_blocking(move || {
        let s = db.backup_settings();
        let d = dir(&s);
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        let tmp = d.join(RESTORE_DB);
        let r = (|| {
            let to = private_file(&tmp).map_err(|e| e.to_string())?;
            if !crate::zip::unpack(zip, "layra.db", to)? {
                return Err("In der ZIP-Datei fehlt layra.db. Ist das ein Layra-Backup?".into());
            }
            check(&tmp)?;
            let safety = create(&db, "vor-wiederherstellung")?;
            let state = db.backup_state();
            let deleted = db.deleted_ebay_orders();
            db.restore_from(&tmp)?;
            db.save_backup_settings(&s)?;
            db.save_backup_state(&state);
            // what eBay users had deleted must not come back
            db.add_deleted_ebay_orders(deleted)?;
            crate::ebay_deletion::clean_up(&db, chrono::Utc::now())?;
            Ok(safety.name)
        })();
        let _ = std::fs::remove_file(&tmp);
        if let Ok(n) = &r {
            tracing::warn!("Backup eingespielt, vorheriger Stand gesichert als {n}");
        }
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Makes a backup called `kind`, then changes the data with `f`. Without a backup nothing
/// is changed. Returns the name of the backup.
pub async fn before<F>(db: Arc<Db>, kind: &'static str, f: F) -> Result<String, String>
where
    F: FnOnce(&Db) -> DbResult<()> + Send + 'static,
{
    let _guard = RUNNING.lock().await;
    tokio::task::spawn_blocking(move || {
        let safety = create(&db, kind)?;
        f(&db)?;
        Ok(safety.name)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The file must be an intact Layra database.
fn check(path: &Path) -> Result<(), String> {
    let c = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("Backup-Datenbank lässt sich nicht öffnen: {e}"))?;
    let ok: String = c
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|_| "layra.db im Backup ist keine gültige Datenbank".to_string())?;
    if ok != "ok" {
        return Err(format!("layra.db im Backup ist beschädigt: {ok}"));
    }
    let tables: i64 = c
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('settings', 'spools', 'jobs')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if tables < 3 {
        return Err("layra.db im Backup ist keine Layra-Datenbank".into());
    }
    Ok(())
}

fn age_secs(ts: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(ts).ok()?;
    Some((chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds())
}

/// Is an automatic backup due?
fn due(s: &BackupSettings, st: &BackupState) -> bool {
    if !s.enabled {
        return false;
    }
    let interval = s.interval_hours.clamp(1, 168) as i64 * 3600;
    let wait = if st.last_error.is_empty() { interval } else { interval.min(RETRY_SECS) };
    // a manual backup also counts, so look at the last successful one too
    let last = if st.last_error.is_empty() { &st.last_ok } else { &st.last_attempt };
    last.is_empty() || age_secs(last).is_none_or(|a| a >= wait - 60)
}

/// Background task: checks every 5 minutes whether an automatic backup is due.
pub async fn scheduler(db: Arc<Db>) {
    tokio::time::sleep(Duration::from_secs(90)).await;
    loop {
        if due(&db.backup_settings(), &db.backup_state()) {
            let _ = run(db.clone(), "").await;
        }
        tokio::time::sleep(Duration::from_secs(300)).await;
    }
}

/// Without a copy on the other server for this long something is wrong there.
const COPY_DAYS: i64 = 2;

/// Header status line.
pub fn status(db: &Db) -> crate::status::System {
    use crate::status::{ago, sys};
    let s = db.backup_settings();
    let st = db.backup_state();
    if !s.enabled {
        return sys("backup", "Backup", "warn", "aus", "Automatische Backups sind ausgeschaltet. Einstellungen → Backups.");
    }
    let where_ = dir(&s).display().to_string();
    if !st.last_error.is_empty() {
        return sys("backup", "Backup", "bad", "fehlgeschlagen", format!("Letzter Versuch {}: {}", ago(age_secs(&st.last_attempt).unwrap_or(0)), st.last_error));
    }
    let Some(age) = (!st.last_ok.is_empty()).then(|| age_secs(&st.last_ok)).flatten() else {
        return sys("backup", "Backup", "warn", "noch keins", format!("Das erste Backup kommt in wenigen Minuten (Ordner {where_})."));
    };
    let mut detail = format!("Letztes Backup {}: {} ({} kB) in {where_}.", ago(age), st.last_file, st.last_size / 1024);
    if !s.webdav_url.trim().is_empty() {
        if st.remote_error.is_empty() {
            detail.push_str(" Kopie auf WebDAV ok.");
        } else {
            detail.push_str(&format!(" Kopie auf WebDAV fehlgeschlagen: {}", st.remote_error));
            // once is a hiccup, after days the reminder tells it too
            let days = age_secs(&st.remote_ok).map(|a| a / 86400);
            if days.is_some_and(|d| d < COPY_DAYS) {
                return sys("backup", "Backup", "warn", "nur lokal", detail);
            }
            detail.push_str(&days.map_or(" Bisher hat noch keine geklappt.".to_string(), |d| format!(" Die letzte ist {d} Tage alt.")));
            return sys("backup", "Backup", "bad", "nur lokal", detail);
        }
    }
    let late = age > s.interval_hours.clamp(1, 168) as i64 * 3600 * 2 + 3600;
    if late {
        sys("backup", "Backup", "warn", "veraltet", detail)
    } else {
        sys("backup", "Backup", "ok", ago(age), detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("layra-backup-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn f(name: &str) -> BackupFile {
        BackupFile { name: name.into(), size: 1, created: String::new() }
    }

    #[test]
    fn names_and_pruning() {
        assert!(valid_name("layra-backup-20261208-064500.zip"));
        assert!(valid_name("layra-backup-20261208-064500-manuell.zip"));
        assert!(!valid_name("layra-backup-../../etc/passwd.zip"));
        assert!(!valid_name("layra.db"));
        assert!(!valid_name("layra-backup-2026/x.zip"));
        // newest first: 3 in December, 2 in November, 1 each in Oct/Sep
        let files: Vec<_> = [
            "layra-backup-20261208-010000.zip",
            "layra-backup-20261207-010000.zip",
            "layra-backup-20261206-010000.zip",
            "layra-backup-20261130-010000.zip",
            "layra-backup-20261101-010000.zip",
            "layra-backup-20261031-010000.zip",
            "layra-backup-20260930-010000.zip",
        ]
        .into_iter()
        .map(f)
        .collect();
        // keep 2 newest + newest of the last 3 months (Dec, Nov, Oct)
        assert_eq!(
            to_prune(&files, 2, 3),
            ["layra-backup-20261206-010000.zip", "layra-backup-20261101-010000.zip", "layra-backup-20260930-010000.zip"]
        );
        assert_eq!(to_prune(&files, 0, 0).len(), 6, "at least one always stays");
        assert!(to_prune(&files, 20, 0).is_empty());
    }

    #[test]
    fn due_rules() {
        let s = BackupSettings::default();
        let mut st = BackupState::default();
        assert!(due(&s, &st), "never made one");
        st.last_ok = crate::db::now();
        st.last_attempt = st.last_ok.clone();
        assert!(!due(&s, &st));
        st.last_ok = (chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339();
        st.last_attempt = st.last_ok.clone();
        assert!(due(&s, &st));
        st.last_error = "voll".into();
        st.last_attempt = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
        assert!(!due(&s, &st), "retry after an hour");
        st.last_attempt = (chrono::Utc::now() - chrono::Duration::minutes(61)).to_rfc3339();
        assert!(due(&s, &st));
        assert!(!due(&BackupSettings { enabled: false, ..s }, &BackupState::default()));
    }

    #[test]
    fn a_copy_that_fails_for_days() {
        let db = Db::open_memory();
        db.save_backup_settings(&BackupSettings { webdav_url: "https://example.org/dav".into(), ..Default::default() }).unwrap();
        let ago = |h: i64| (chrono::Utc::now() - chrono::Duration::hours(h)).to_rfc3339();
        let level = |remote_ok: String, error: &str| {
            db.save_backup_state(&BackupState { last_ok: ago(1), last_attempt: ago(1), remote_ok, remote_error: error.into(), ..Default::default() });
            status(&db).level
        };
        assert_eq!(level(ago(1), ""), "ok");
        assert_eq!(level(ago(25), "HTTP 500"), "warn");
        assert_eq!(level(ago(49), "HTTP 500"), "bad", "the reminder tells it");
        assert_eq!(level(String::new(), "HTTP 500"), "bad", "it never worked");
    }

    #[tokio::test]
    async fn backup_and_restore() {
        let dir = tmpdir("run");
        let db = Arc::new(Db::open_memory());
        let s = BackupSettings { dir: dir.join("backups").to_string_lossy().into(), keep: 3, keep_months: 0, ..Default::default() };
        db.save_backup_settings(&s).unwrap();
        db.set_setting("test", "vorher").unwrap();
        let oid = db.create_order(&crate::orders::OrderInput { customer_name: "Erika Muster".into(), ..Default::default() }).unwrap();
        db.add_item(oid, &crate::orders::ItemInput { description: "Vase".into(), unit_price: 25.0, ..Default::default() }).unwrap();
        let inv_id = db.create_invoice(oid, &Default::default()).unwrap();
        let inv = db.invoice(inv_id).unwrap().unwrap();

        let purchase = serde_json::json!({
            "orderId": "1-1", "orderPaymentStatus": "PAID", "orderFulfillmentStatus": "NOT_STARTED", "cancelStatus": { "cancelState": "CANCELED" },
            "buyer": { "username": "erika42" }, "lineItems": [{ "title": "Vase", "quantity": 1 }],
        });
        let sold = crate::ebay_orders::import(&db, &purchase).unwrap().unwrap();

        // left over from a crash
        let folder = dir.join("backups");
        std::fs::create_dir_all(&folder).unwrap();
        for f in [".layra-backup-20261201-010000.zip.part", ".layra-backup.tmp.db-journal", RESTORE_DB, ".anderes"] {
            std::fs::write(folder.join(f), b"x").unwrap();
        }
        let file = run(db.clone(), "manuell").await.unwrap();
        assert!(file.name.ends_with("-manuell.zip"));
        let mut left: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, [".anderes", file.name.as_str()]);
        assert_eq!(file.size, folder.join(&file.name).metadata().unwrap().len());
        let zip = std::fs::read(dir.join("backups").join(&file.name)).unwrap();
        #[cfg(unix)]
        {
            let mode = std::os::unix::fs::MetadataExt::mode(&dir.join("backups").join(&file.name).metadata().unwrap());
            assert_eq!(mode & 0o007, 0, "not for other users of the machine");
        }
        let names = crate::zip::names(&zip).unwrap();
        let year = &inv.date[..4];
        assert!(names.contains(&format!("rechnungen/{year}/Rechnung-{}.pdf", inv.number)), "{names:?}");
        assert!(crate::zip::read(&zip, &format!("rechnungen/{year}/Rechnung-{}.pdf", inv.number)).unwrap().unwrap().starts_with(b"%PDF"));
        assert!(names.contains(&"rechnungen/rechnungen.csv".to_string()));
        let st = db.backup_state();
        assert_eq!(st.last_file, file.name);
        assert!(st.last_error.is_empty());
        assert_eq!(status(&db).level, "ok");

        // change things, then restore the backup
        db.set_setting("test", "nachher").unwrap();
        let s2 = BackupSettings { keep: 5, ..s.clone() };
        db.save_backup_settings(&s2).unwrap();
        // the buyer closes the eBay account after the backup
        db.add_deleted_ebay_orders(vec![("1-1".into(), crate::db::now())]).unwrap();
        let upload = || axum::body::Body::new(crate::file_body::FileBody::open(&folder.join(&file.name)).unwrap());
        let safety = restore(db.clone(), receive(&db, upload()).await.unwrap()).await.unwrap();
        assert!(std::fs::read_dir(&folder).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".layra")));
        assert!(safety.contains("vor-wiederherstellung"));
        assert_eq!(db.setting("test").as_deref(), Some("vorher"));
        assert_eq!((db.order(sold).unwrap().unwrap().customer_name.as_str(), db.ebay_order_for(sold).unwrap().buyer.as_str()), ("", ""), "the buyer's data stay deleted");
        assert_eq!(db.invoices().unwrap().len(), 1);
        assert_eq!(db.backup_settings(), s2, "this server's backup settings stay");
        assert_eq!(list(&s2).len(), 2);

        // pruning keeps 3
        for _ in 0..3 {
            run(db.clone(), "manuell").await.unwrap();
        }
        assert_eq!(list(&s2).len(), 5);
        db.save_backup_settings(&s).unwrap();
        run(db.clone(), "").await.unwrap();
        assert_eq!(list(&s).len(), 3);

        // garbage is refused, nothing changes
        assert!(restore(db.clone(), std::io::Cursor::new(b"kein zip")).await.is_err());
        for (name, why) in [("layra.db", "keine gültige Datenbank"), ("anderes.db", "fehlt layra.db")] {
            let mut z = crate::zip::Writer::new(chrono::Local::now().naive_local());
            z.add(name, b"keine datenbank").unwrap();
            let e = restore(db.clone(), std::io::Cursor::new(z.finish())).await.unwrap_err();
            assert!(e.contains(why), "{e}");
        }
        assert_eq!(db.invoices().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn work_goes_on_during_a_backup() {
        let dir = tmpdir("while");
        // a database in memory has only one connection
        let mut db = Db::open_memory();
        if !db.is_postgres() {
            db = Db::open(&dir.join("layra.db").to_string_lossy()).unwrap();
        }
        let p = db.create_product(&crate::orders::ProductInput { name: "Vase".into(), ..Default::default() }).unwrap();
        let picture = |n: u8| [&b"\x89PNG\r\n\x1a\n"[..], &[n; 20_000]].concat();
        for n in 0..12 {
            db.add_product_image(p, &format!("{n}.png"), "image/png", &picture(n)).unwrap();
        }
        db.set_setting("test", "fertig").unwrap();
        let copy = dir.join("kopie.db");
        db.atomic(|| {
            db.set_setting("test", "halb")?;
            // would wait forever for the connection of this thread
            std::thread::scope(|s| s.spawn(|| db.snapshot(&copy)).join().unwrap())
        })
        .unwrap();
        assert_eq!(db.setting("test").as_deref(), Some("halb"));
        let copy = Db::open(&copy.to_string_lossy()).unwrap();
        assert_eq!(copy.setting("test").as_deref(), Some("fertig"), "nothing half done");
        let images = copy.product_images(p).unwrap();
        assert_eq!(images.len(), 12);
        for (n, i) in images.iter().enumerate() {
            assert!(copy.product_image(i.id).unwrap().unwrap().1 == picture(n as u8));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn webdav_copy() {
        use axum::extract::{Request, State};
        use std::sync::Mutex;
        type Log = Arc<Mutex<Vec<String>>>;
        async fn dav(State(log): State<Log>, req: Request) -> axum::http::StatusCode {
            let auth = req.headers().get("authorization").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
            let line = format!("{} {}", req.method(), req.uri().path());
            let mut l = log.lock().unwrap();
            if auth != "Basic bmlrbGFzOmdlaGVpbQ==" {
                return axum::http::StatusCode::UNAUTHORIZED;
            }
            let has_dir = l.iter().any(|x| x.starts_with("MKCOL"));
            l.push(line.clone());
            if line.starts_with("PUT") && !has_dir { axum::http::StatusCode::CONFLICT } else { axum::http::StatusCode::CREATED }
        }
        let log: Log = Default::default();
        let app = axum::Router::new().fallback(dav).with_state(log.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let dir = tmpdir("dav");
        let db = Arc::new(Db::open_memory());
        let mut s = BackupSettings {
            dir: dir.to_string_lossy().into(),
            keep: 1,
            keep_months: 0,
            webdav_url: format!("http://{addr}/remote.php/dav/files/niklas/layra/"),
            webdav_user: "niklas".into(),
            webdav_password: "falsch".into(),
            ..Default::default()
        };
        assert!(test_webdav(&s).await.unwrap_err().contains("Passwort"));
        s.webdav_password = "geheim".into();
        test_webdav(&s).await.unwrap();
        db.save_backup_settings(&s).unwrap();
        let a = run(db.clone(), "manuell").await.unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let b = run(db.clone(), "").await.unwrap();
        assert!(db.backup_state().remote_error.is_empty());
        assert!(!db.backup_state().remote_ok.is_empty());
        let l = log.lock().unwrap().clone();
        let base = "/remote.php/dav/files/niklas/layra";
        assert_eq!(l[0], format!("PUT {base}/layra-verbindungstest.txt"));
        assert_eq!(l[1], format!("MKCOL {base}/"));
        assert!(l.contains(&format!("DELETE {base}/layra-verbindungstest.txt")));
        assert!(l.contains(&format!("PUT {base}/{}", b.name)));
        assert!(l.contains(&format!("DELETE {base}/{}", a.name)), "pruned locally, so also remotely: {l:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failure_is_reported() {
        let dir = tmpdir("fail");
        let db = Arc::new(Db::open_memory());
        // a file where the folder should be
        std::fs::write(dir.join("blockiert"), b"x").unwrap();
        db.save_backup_settings(&BackupSettings { dir: dir.join("blockiert").to_string_lossy().into(), ..Default::default() }).unwrap();
        assert!(run(db.clone(), "").await.is_err());
        assert!(!db.backup_state().last_error.is_empty());
        assert_eq!(status(&db).level, "bad");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
