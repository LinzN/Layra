//! Login: user accounts with passwords (Argon2), sessions in a cookie, and API tokens.
//!
//! - The web interface needs a session (login page). Without any user, Layra asks for the first
//!   admin account (setup page); a password from the config.yml becomes that account.
//! - API tokens (Bearer) are for other programs: "shop" tokens may only use /api/shop/,
//!   "admin" tokens the whole API. Only a hash of each token is stored.
//! - API clients may also use HTTP basic auth with a Layra user.

use crate::db::{now, Db, DbResult};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use crate::sql::{params, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS users (
    id         INTEGER PRIMARY KEY,
    username   TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password   TEXT NOT NULL,
    created    TEXT NOT NULL,
    last_login TEXT
);
CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL,
    created    TEXT NOT NULL,
    expires    TEXT NOT NULL,
    agent      TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS api_tokens (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    scope      TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    prefix     TEXT NOT NULL,
    created    TEXT NOT NULL,
    last_used  TEXT,
    revoked    TEXT
);
"#;

pub const COOKIE: &str = "layra_session";
pub const SESSION_DAYS: i64 = 30;
pub const SCOPES: &[&str] = &["shop", "admin"];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub created: String,
    pub last_login: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ApiToken {
    pub id: i64,
    pub name: String,
    pub scope: String,
    /// First characters, to recognise the token.
    pub prefix: String,
    pub created: String,
    pub last_used: Option<String>,
    pub revoked: Option<String>,
}

/// Who made a request.
#[derive(Clone, Debug, PartialEq)]
pub enum Caller {
    User(i64),
    Token { id: i64, scope: String },
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("system random generator");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|x| format!("{x:02x}")).collect()
}

pub fn hash_password(pw: &str) -> DbResult<String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(err)?;
    let salt = SaltString::encode_b64(&salt).map_err(err)?;
    Ok(Argon2::default().hash_password(pw.as_bytes(), &salt).map_err(err)?.to_string())
}

fn verify(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

fn check_password(pw: &str) -> DbResult<()> {
    if pw.chars().count() < 8 {
        return Err("Das Passwort braucht mindestens 8 Zeichen".into());
    }
    Ok(())
}

fn check_username(u: &str) -> DbResult<String> {
    let u = u.trim();
    if u.is_empty() || u.chars().count() > 64 || u.contains(':') {
        return Err("Ungültiger Benutzername".into());
    }
    Ok(u.to_string())
}

// ---------- failed logins ----------

static FAILS: Mutex<Option<HashMap<String, (u32, Instant)>>> = Mutex::new(None);
const MAX_FAILS: u32 = 5;
const LOCK: Duration = Duration::from_secs(15 * 60);

/// Too many failed logins for this name (or client) in the last 15 minutes.
pub fn locked(key: &str) -> bool {
    let mut g = FAILS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    match m.get(key) {
        Some((n, t)) if t.elapsed() < LOCK => *n >= MAX_FAILS,
        Some(_) => {
            m.remove(key);
            false
        }
        None => false,
    }
}

fn record(key: &str, ok: bool) {
    let mut g = FAILS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    if ok {
        m.remove(key);
    } else {
        let e = m.entry(key.to_string()).or_insert((0, Instant::now()));
        if e.1.elapsed() >= LOCK {
            *e = (0, Instant::now());
        }
        e.0 += 1;
    }
}

impl Db {
    pub fn users(&self) -> DbResult<Vec<User>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id, username, created, last_login FROM users ORDER BY username COLLATE NOCASE").map_err(err)?;
        let rows = st
            .query_map([], |r| Ok(User { id: r.get(0)?, username: r.get(1)?, created: r.get(2)?, last_login: r.get(3)? }))
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn has_users(&self) -> bool {
        self.c().query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0)).unwrap_or(0) > 0
    }

    pub fn user(&self, id: i64) -> Option<User> {
        self.users().ok()?.into_iter().find(|u| u.id == id)
    }

    pub fn create_user(&self, username: &str, password: &str) -> DbResult<i64> {
        let username = check_username(username)?;
        check_password(password)?;
        let hash = hash_password(password)?;
        let c = self.c();
        c.execute("INSERT INTO users (username, password, created) VALUES (?1, ?2, ?3)", params![username, hash, now()])
            .map_err(|e| if e.to_string().contains("UNIQUE") { format!("{username} gibt es schon") } else { err(e) })?;
        Ok(c.last_insert_rowid())
    }

    pub fn set_password(&self, id: i64, password: &str) -> DbResult<()> {
        check_password(password)?;
        let hash = hash_password(password)?;
        let n = self.c().execute("UPDATE users SET password = ?2 WHERE id = ?1", params![id, hash]).map_err(err)?;
        if n == 0 {
            return Err("Benutzer nicht gefunden".into());
        }
        Ok(())
    }

    /// Deletes a user and its sessions. The last user stays.
    pub fn delete_user(&self, id: i64) -> DbResult<()> {
        if self.users()?.len() <= 1 {
            return Err("Der letzte Benutzer kann nicht gelöscht werden".into());
        }
        let c = self.c();
        c.execute("DELETE FROM sessions WHERE user_id = ?1", params![id]).map_err(err)?;
        c.execute("DELETE FROM users WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }

    /// Checks name and password. `None` for wrong data or a locked name.
    pub fn check_login(&self, username: &str, password: &str) -> DbResult<Option<i64>> {
        let key = username.trim().to_lowercase();
        if locked(&key) {
            return Err("Zu viele Fehlversuche. Versuche es in 15 Minuten wieder.".into());
        }
        let row: Option<(i64, String)> = self
            .c()
            .query_row("SELECT id, password FROM users WHERE username = ?1", params![username.trim()], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(err)?;
        let ok = match &row {
            Some((_, hash)) => verify(password, hash),
            None => {
                // same work for unknown names
                let _ = verify(password, "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
                false
            }
        };
        record(&key, ok);
        Ok(if ok { row.map(|r| r.0) } else { None })
    }

    /// New session for a user; returns the cookie value.
    pub fn create_session(&self, user_id: i64, agent: &str) -> DbResult<String> {
        let token = random_hex(32);
        let expires = (chrono::Utc::now() + chrono::Duration::days(SESSION_DAYS)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let c = self.c();
        c.execute(
            "INSERT INTO sessions (token_hash, user_id, created, expires, agent) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sha(&token), user_id, now(), expires, agent.chars().take(200).collect::<String>()],
        )
        .map_err(err)?;
        c.execute("UPDATE users SET last_login = ?2 WHERE id = ?1", params![user_id, now()]).map_err(err)?;
        c.execute("DELETE FROM sessions WHERE expires < ?1", params![now()]).map_err(err)?;
        Ok(token)
    }

    /// The user of a valid session. Sessions are extended while in use.
    pub fn session_user(&self, token: &str) -> Option<i64> {
        let h = sha(token);
        let c = self.c();
        let (uid, expires): (i64, String) = c
            .query_row("SELECT user_id, expires FROM sessions WHERE token_hash = ?1", params![h], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .ok()??;
        let t = now();
        if expires < t {
            let _ = c.execute("DELETE FROM sessions WHERE token_hash = ?1", params![h]);
            return None;
        }
        // extend once a day at most
        let renew = (chrono::Utc::now() + chrono::Duration::days(SESSION_DAYS - 1)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        if expires < renew {
            let new = (chrono::Utc::now() + chrono::Duration::days(SESSION_DAYS)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
            let _ = c.execute("UPDATE sessions SET expires = ?2 WHERE token_hash = ?1", params![h, new]);
        }
        Some(uid)
    }

    pub fn delete_session(&self, token: &str) {
        let _ = self.c().execute("DELETE FROM sessions WHERE token_hash = ?1", params![sha(token)]);
    }

    /// Logs a user out everywhere (e.g. after a password change), except `keep`.
    pub fn delete_sessions(&self, user_id: i64, keep: Option<&str>) {
        let keep = keep.map(sha).unwrap_or_default();
        let _ = self.c().execute("DELETE FROM sessions WHERE user_id = ?1 AND token_hash != ?2", params![user_id, keep]);
    }

    pub fn api_tokens(&self) -> DbResult<Vec<ApiToken>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT id, name, scope, prefix, created, last_used, revoked FROM api_tokens ORDER BY revoked IS NOT NULL, id DESC")
            .map_err(err)?;
        let rows = st
            .query_map([], |r| {
                Ok(ApiToken { id: r.get(0)?, name: r.get(1)?, scope: r.get(2)?, prefix: r.get(3)?, created: r.get(4)?, last_used: r.get(5)?, revoked: r.get(6)? })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Creates a token and returns it in plain text (shown once).
    pub fn create_api_token(&self, name: &str, scope: &str) -> DbResult<(i64, String)> {
        if !SCOPES.contains(&scope) {
            return Err("Ungültige Berechtigung".into());
        }
        let name = name.trim();
        if name.is_empty() {
            return Err("Der Token braucht einen Namen".into());
        }
        let token = format!("layra_{}_{}", scope, random_hex(24));
        self.store_token(name, scope, &token)
            .map(|id| (id, token))
    }

    fn store_token(&self, name: &str, scope: &str, token: &str) -> DbResult<i64> {
        // enough to recognise the token, never the whole of a short (older) one
        let keep = if token.starts_with("layra_") { 14 } else { (token.chars().count() / 3).min(6) };
        let prefix: String = token.chars().take(keep).collect();
        let c = self.c();
        c.execute(
            "INSERT INTO api_tokens (name, scope, token_hash, prefix, created) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![name, scope, sha(token), prefix, now()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn revoke_api_token(&self, id: i64) -> DbResult<()> {
        let n = self
            .c()
            .execute("UPDATE api_tokens SET revoked = ?2 WHERE id = ?1 AND revoked IS NULL", params![id, now()])
            .map_err(err)?;
        if n == 0 {
            return Err("Token nicht gefunden oder schon widerrufen".into());
        }
        Ok(())
    }

    /// The valid token with this value: (id, scope).
    pub fn check_api_token(&self, token: &str) -> Option<(i64, String)> {
        let c = self.c();
        let (id, scope): (i64, String) = c
            .query_row("SELECT id, scope FROM api_tokens WHERE token_hash = ?1 AND revoked IS NULL", params![sha(token.trim())], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
            .ok()??;
        let _ = c.execute("UPDATE api_tokens SET last_used = ?2 WHERE id = ?1", params![id, now()]);
        Some((id, scope))
    }

    /// Start-up: the config.yml login becomes the first user, the old shop token a shop token.
    pub fn migrate_auth(&self, username: &str, password: &str) {
        if !self.has_users() && !password.is_empty() {
            let name = if username.trim().is_empty() { "admin" } else { username };
            // the old password may be shorter than the new minimum
            match hash_password(password).and_then(|h| {
                self.c()
                    .execute("INSERT INTO users (username, password, created) VALUES (?1, ?2, ?3)", params![name.trim(), h, now()])
                    .map_err(err)
            }) {
                Ok(_) => tracing::info!("Login: Benutzer {name} aus der config.yml übernommen"),
                Err(e) => tracing::warn!("Login: Benutzer aus der config.yml nicht übernommen: {e}"),
            }
        }
        let mut shop = self.shop_settings();
        if !shop.token.trim().is_empty() {
            if self.store_token("Shop (bisheriger Token)", "shop", shop.token.trim()).is_ok() {
                tracing::info!("API-Tokens: bisherigen Shop-Token übernommen");
            }
            shop.token.clear();
            let _ = self.save_shop_settings(&shop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_sessions_and_tokens() {
        let db = Db::open_memory();
        assert!(!db.has_users());
        assert!(db.create_user("niklas", "kurz").is_err());
        let id = db.create_user("Niklas", "geheim123").unwrap();
        assert!(db.create_user("niklas", "geheim123").is_err(), "names are unique, case ignored");
        assert_eq!(db.check_login("niklas", "geheim123").unwrap(), Some(id));
        assert_eq!(db.check_login("niklas", "falsch").unwrap(), None);
        let s = db.create_session(id, "test").unwrap();
        assert_eq!(db.session_user(&s), Some(id));
        db.delete_session(&s);
        assert_eq!(db.session_user(&s), None);
        assert!(db.delete_user(id).is_err(), "last user stays");

        let (tid, tok) = db.create_api_token("Shop", "shop").unwrap();
        assert!(tok.starts_with("layra_shop_"));
        assert_eq!(db.check_api_token(&tok), Some((tid, "shop".into())));
        assert!(db.api_tokens().unwrap()[0].last_used.is_some());
        db.revoke_api_token(tid).unwrap();
        assert_eq!(db.check_api_token(&tok), None);
        assert!(db.create_api_token("x", "root").is_err());
    }

    #[test]
    fn lockout_after_failures() {
        let db = Db::open_memory();
        db.create_user("lock", "geheim123").unwrap();
        for _ in 0..MAX_FAILS {
            assert_eq!(db.check_login("lock", "x").unwrap(), None);
        }
        assert!(db.check_login("lock", "geheim123").is_err());
    }

    #[test]
    fn migrates_config_login_and_shop_token() {
        let db = Db::open_memory();
        let mut shop = db.shop_settings();
        shop.token = "alt123".into();
        db.save_shop_settings(&shop).unwrap();
        db.migrate_auth("admin", "pw");
        assert_eq!(db.users().unwrap()[0].username, "admin");
        assert!(db.check_login("admin", "pw").unwrap().is_some());
        assert_eq!(db.check_api_token("alt123").map(|t| t.1), Some("shop".into()));
        assert!(db.shop_settings().token.is_empty());
    }
}
