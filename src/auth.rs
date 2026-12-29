//! Login: user accounts with passwords (Argon2), sessions in a cookie, and API tokens.
//!
//! - The web interface needs a session (login page). Without any user, Layra asks for the first
//!   admin account (setup page); a password from the config.yml becomes that account.
//! - API tokens (Bearer) are for other programs: "shop" tokens may only use /api/shop/,
//!   "admin" tokens the whole API. Only a hash of each token is stored.
//! - API clients may also use HTTP basic auth with a Layra user (without two-factor authentication).
//! - Wrong passwords are counted per address of the visitor, see `check_login`.
//! - The second step of a login is in `two_factor.rs`.

use crate::db::{now, Db, DbResult};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use crate::sql::{params, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::IpAddr;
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

pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    // where the login came from
    ("sessions", "address", "TEXT NOT NULL DEFAULT ''"),
    // when the password was entered last
    ("sessions", "confirmed", "TEXT NOT NULL DEFAULT ''"),
];

pub const COOKIE: &str = "layra_session";
pub const SESSION_DAYS: i64 = 30;
/// How long a password entered counts for what needs it again.
const CONFIRMED_MINUTES: i64 = 15;
pub const SCOPES: &[&str] = &["shop", "admin"];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub created: String,
    pub last_login: Option<String>,
    pub two_factor: bool,
    /// Recovery codes left.
    pub recovery_codes: i64,
}

/// A device somebody is logged in on.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Device {
    /// Start of the token's hash.
    pub id: String,
    pub created: String,
    /// To the day: a session is extended once a day at most.
    pub last_used: String,
    pub agent: String,
    pub address: String,
    pub current: bool,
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
    /// `confirmed`: the password was entered in the last minutes.
    User { id: i64, confirmed: bool },
    Token { id: i64, scope: String },
}

pub(crate) fn random(bytes: usize) -> DbResult<Vec<u8>> {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).map_err(err)?;
    Ok(b)
}

fn random_hex(bytes: usize) -> DbResult<String> {
    Ok(random(bytes)?.iter().map(|x| format!("{x:02x}")).collect())
}

/// Time in the format of `now()`.
fn from_now(d: chrono::Duration) -> String {
    (chrono::Utc::now() + d).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub(crate) fn sha(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|x| format!("{x:02x}")).collect()
}

pub fn hash_password(pw: &str) -> DbResult<String> {
    let salt = SaltString::encode_b64(&random(16)?).map_err(err)?;
    Ok(Argon2::default().hash_password(pw.as_bytes(), &salt).map_err(err)?.to_string())
}

/// Result of a login attempt.
#[derive(Clone, Debug, PartialEq)]
pub enum Login {
    /// The user, and what it should know (or nothing).
    Ok(i64, String),
    /// Wrong name or password, or from outside without two-factor authentication.
    Wrong,
    /// Too many wrong passwords, the password was not checked.
    Locked,
    /// The password is right, the code is still missing.
    NeedsCode,
    WrongCode,
    /// Too many wrong codes: only a recovery code gets in.
    CodesLocked,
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

/// Wrong passwords with the time of the first one, per address and name and per address alone.
/// Never per name alone: then anyone could keep the owner out with five wrong passwords.
static FAILS: Mutex<BTreeMap<String, (u32, Instant)>> = Mutex::new(BTreeMap::new());
const MAX_FAILS: u32 = 5;
/// From one address with different names.
const MAX_FAILS_ADDRESS: u32 = 20;
const LOCK: Duration = Duration::from_secs(15 * 60);
/// Entries kept in memory.
const MAX_ENTRIES: usize = 10_000;

/// Keys in `FAILS`. One IPv6 line has a whole /64 network of addresses, so that counts as one.
fn fail_keys(client: IpAddr, username: &str) -> [String; 2] {
    let address = match client {
        IpAddr::V4(a) => a.to_string(),
        IpAddr::V6(a) => a.segments()[..4].iter().map(|s| format!("{s:x}:")).collect(),
    };
    let name: String = username.trim().to_lowercase().chars().take(64).collect();
    [format!("{address} {name}"), address]
}

/// Too many wrong passwords from this address in the last 15 minutes.
pub fn locked(client: IpAddr, username: &str) -> bool {
    let fails = FAILS.lock().unwrap_or_else(|e| e.into_inner());
    let over = |key: &str, max: u32| fails.get(key).is_some_and(|(n, t)| *n >= max && t.elapsed() < LOCK);
    let [name, address] = fail_keys(client, username);
    over(&name, MAX_FAILS) || over(&address, MAX_FAILS_ADDRESS)
}

fn record(client: IpAddr, username: &str, ok: bool) {
    let mut fails = FAILS.lock().unwrap_or_else(|e| e.into_inner());
    let [name, address] = fail_keys(client, username);
    if ok {
        fails.remove(&name);
        return;
    }
    if fails.len() >= MAX_ENTRIES {
        fails.retain(|_, (_, t)| t.elapsed() < LOCK);
        while fails.len() >= MAX_ENTRIES {
            let oldest = fails.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone());
            fails.remove(&oldest.unwrap_or_default());
        }
    }
    for key in [name, address] {
        let e = fails.entry(key).or_insert((0, Instant::now()));
        if e.1.elapsed() >= LOCK {
            *e = (0, Instant::now());
        }
        e.0 += 1;
    }
}

impl Db {
    pub fn users(&self) -> DbResult<Vec<User>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT id, username, created, last_login, totp, (SELECT COUNT(*) FROM recovery_codes WHERE user_id = users.id)
                 FROM users ORDER BY username COLLATE NOCASE",
            )
            .map_err(err)?;
        let rows = st
            .query_map([], |r| {
                Ok(User {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    created: r.get(2)?,
                    last_login: r.get(3)?,
                    two_factor: !r.get::<_, String>(4)?.is_empty(),
                    recovery_codes: r.get(5)?,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Without users, anyone may create the first one. So a database error means "yes".
    pub fn has_users(&self) -> bool {
        self.c().query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0)).map(|n| n > 0).unwrap_or(true)
    }

    pub fn user(&self, id: i64) -> Option<User> {
        self.users().ok()?.into_iter().find(|u| u.id == id)
    }

    pub fn create_user(&self, username: &str, password: &str) -> DbResult<i64> {
        self.insert_user(username, password, false)?.ok_or_else(|| "Benutzer nicht angelegt".into())
    }

    /// The first account; `None` if there is one already (also when two try at the same time).
    pub fn create_first_user(&self, username: &str, password: &str) -> DbResult<Option<i64>> {
        self.insert_user(username, password, true)
    }

    fn insert_user(&self, username: &str, password: &str, first: bool) -> DbResult<Option<i64>> {
        let username = check_username(username)?;
        check_password(password)?;
        let hash = hash_password(password)?;
        let c = self.c(); // held for both statements
        if first && c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0)).map_err(err)? > 0 {
            return Ok(None);
        }
        c.execute("INSERT INTO users (username, password, created) VALUES (?1, ?2, ?3)", params![username, hash, now()])
            .map_err(|e| if e.to_string().to_lowercase().contains("unique") { format!("{username} gibt es schon") } else { err(e) })?;
        Ok(Some(c.last_insert_rowid()))
    }

    pub fn set_password(&self, id: i64, password: &str) -> DbResult<()> {
        check_password(password)?;
        let hash = hash_password(password)?;
        // whoever tried codes with the old password has to start again
        let n = self.c().execute("UPDATE users SET password = ?2, code_fails = 0 WHERE id = ?1", params![id, hash]).map_err(err)?;
        if n == 0 {
            return Err("Benutzer nicht gefunden".into());
        }
        Ok(())
    }

    /// Deletes a user and its sessions. The last user stays.
    pub fn delete_user(&self, id: i64) -> DbResult<()> {
        self.atomic(|| {
            if self.users()?.len() <= 1 {
                return Err("Der letzte Benutzer kann nicht gelöscht werden".into());
            }
            let c = self.c();
            c.execute("DELETE FROM sessions WHERE user_id = ?1", params![id]).map_err(err)?;
            c.execute("DELETE FROM recovery_codes WHERE user_id = ?1", params![id]).map_err(err)?;
            c.execute("DELETE FROM users WHERE id = ?1", params![id]).map_err(err)?;
            Ok(())
        })
    }

    /// Checks a login from `client`: name, password and, with two-factor authentication, the code
    /// (`""` if none was given). From outside the own network only users with two-factor
    /// authentication get in. After 5 wrong tries for a name (or 20 for several names) from one
    /// address, that address has to wait 15 minutes.
    pub fn check_login(&self, client: IpAddr, username: &str, password: &str, code: &str) -> DbResult<Login> {
        if locked(client, username) {
            return Ok(Login::Locked);
        }
        let row: Option<(i64, String, String)> = self
            .c()
            .query_row("SELECT id, password, totp FROM users WHERE username = ?1", params![username.trim()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()
            .map_err(err)?;
        // same work for unknown names
        let hash = row.as_ref().map_or("$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", |r| &r.1);
        let right = verify(password, hash);
        // without the name if there is no such user: it may be a password in the wrong field
        let name = row.as_ref().map_or("(unbekannter Benutzer)", |_| username.trim());
        let login = match &row {
            Some((id, _, totp)) if right && !totp.is_empty() => self.check_code(*id, code)?,
            Some((id, ..)) if right && crate::guard::private(client) => Login::Ok(*id, String::new()),
            Some(_) if right => {
                // answered like a wrong password, so that nobody outside learns that it is right
                tracing::warn!("Login abgelehnt: {name} von {client}, von außen nur mit Zwei-Faktor-Anmeldung");
                record(client, username, false);
                return Ok(Login::Wrong);
            }
            _ => Login::Wrong,
        };
        match &login {
            Login::Ok(..) => record(client, username, true),
            Login::Wrong | Login::Locked => {
                tracing::warn!("Login fehlgeschlagen: {name} von {client}");
                record(client, username, false);
            }
            Login::WrongCode => {
                tracing::warn!("Login fehlgeschlagen: {name} von {client}, Passwort richtig, Code falsch");
                record(client, username, false);
            }
            // nothing was tried
            Login::NeedsCode | Login::CodesLocked => {}
        }
        Ok(login)
    }

    /// New session for a user; returns the cookie value.
    pub fn create_session(&self, user_id: i64, agent: &str, client: IpAddr) -> DbResult<String> {
        let token = random_hex(32)?;
        let c = self.c();
        c.execute(
            "INSERT INTO sessions (token_hash, user_id, created, expires, agent, address, confirmed) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?3)",
            params![
                sha(&token),
                user_id,
                now(),
                from_now(chrono::Duration::days(SESSION_DAYS)),
                agent.chars().take(200).collect::<String>(),
                client.to_string()
            ],
        )
        .map_err(err)?;
        c.execute("UPDATE users SET last_login = ?2 WHERE id = ?1", params![user_id, now()]).map_err(err)?;
        c.execute("DELETE FROM sessions WHERE expires < ?1", params![now()]).map_err(err)?;
        Ok(token)
    }

    /// The user of a valid session and whether the password was entered in the last minutes.
    /// Sessions are extended while in use.
    pub fn session_user(&self, token: &str) -> Option<(i64, bool)> {
        let h = sha(token);
        let c = self.c();
        let (uid, expires, confirmed): (i64, String, String) = c
            .query_row("SELECT user_id, expires, confirmed FROM sessions WHERE token_hash = ?1", params![h], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()
            .ok()??;
        let t = now();
        if expires < t {
            let _ = c.execute("DELETE FROM sessions WHERE token_hash = ?1", params![h]);
            return None;
        }
        // extend once a day at most
        if expires < from_now(chrono::Duration::days(SESSION_DAYS - 1)) {
            let new = from_now(chrono::Duration::days(SESSION_DAYS));
            let _ = c.execute("UPDATE sessions SET expires = ?2 WHERE token_hash = ?1", params![h, new]);
        }
        Some((uid, confirmed >= from_now(-chrono::Duration::minutes(CONFIRMED_MINUTES))))
    }

    /// The password was entered again in this session.
    pub fn confirm_session(&self, token: &str) -> DbResult<()> {
        self.c().execute("UPDATE sessions SET confirmed = ?2 WHERE token_hash = ?1", params![sha(token), now()]).map_err(err)?;
        Ok(())
    }

    /// Where a user is logged in, the last login first. `current` is the token of this browser.
    pub fn devices(&self, user_id: i64, current: &str) -> DbResult<Vec<Device>> {
        let current = sha(current);
        let c = self.c();
        let mut st = c
            .prepare("SELECT token_hash, created, expires, agent, address FROM sessions WHERE user_id = ?1 AND expires >= ?2 ORDER BY created DESC")
            .map_err(err)?;
        let rows = st
            .query_map(params![user_id, now()], |r| {
                let (hash, expires): (String, String) = (r.get(0)?, r.get(2)?);
                let used = chrono::DateTime::parse_from_rfc3339(&expires).map(|t| t - chrono::Duration::days(SESSION_DAYS));
                Ok(Device {
                    id: hash[..16].to_string(),
                    created: r.get(1)?,
                    last_used: used.map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default(),
                    agent: r.get(3)?,
                    address: r.get(4)?,
                    current: hash == current,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Logs a user out on one device (see `devices`).
    pub fn end_device(&self, user_id: i64, id: &str) -> DbResult<()> {
        let n = self.c().execute("DELETE FROM sessions WHERE user_id = ?1 AND substr(token_hash, 1, 16) = ?2", params![user_id, id]).map_err(err)?;
        if n == 0 {
            return Err("Das Gerät ist schon abgemeldet".into());
        }
        Ok(())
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
        let token = format!("layra_{}_{}", scope, random_hex(24)?);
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
        let (id, scope, used): (i64, String, Option<String>) = c
            .query_row("SELECT id, scope, last_used FROM api_tokens WHERE token_hash = ?1 AND revoked IS NULL", params![sha(token.trim())], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()
            .ok()??;
        // to the minute is enough, the shop asks often
        let now = now();
        if used.as_deref().and_then(|t| t.get(..16)) != now.get(..16) {
            let _ = c.execute("UPDATE api_tokens SET last_used = ?2 WHERE id = ?1", params![id, now]);
        }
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

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn users_sessions_and_tokens() {
        let db = Db::open_memory();
        assert!(!db.has_users());
        assert!(db.create_user("niklas", "kurz").is_err());
        let id = db.create_user("Niklas", "geheim123").unwrap();
        assert!(db.create_user("niklas", "geheim123").is_err(), "names are unique, case ignored");
        assert_eq!(db.check_login(ip("10.1.0.1"), "niklas", "geheim123", "").unwrap(), Login::Ok(id, String::new()));
        assert_eq!(db.check_login(ip("10.1.0.1"), "niklas", "falsch", "").unwrap(), Login::Wrong);
        let s = db.create_session(id, "test", ip("10.1.0.1")).unwrap();
        assert_eq!(db.session_user(&s), Some((id, true)));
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
        let id = db.create_user("lock", "geheim123").unwrap();
        let bad = ip("192.0.2.66");
        for _ in 0..MAX_FAILS {
            assert_eq!(db.check_login(bad, "lock", "x", "").unwrap(), Login::Wrong);
        }
        assert_eq!(db.check_login(bad, " LOCK ", "geheim123", "").unwrap(), Login::Locked);
        assert_eq!(db.check_login(ip("10.1.0.2"), "lock", "geheim123", "").unwrap(), Login::Ok(id, String::new()), "the owner is not locked out");

        // one address tries many names
        for i in MAX_FAILS..MAX_FAILS_ADDRESS {
            record(bad, &format!("name{i}"), false);
        }
        assert!(locked(bad, "lock") && locked(bad, "somebody"));
        assert!(!locked(ip("192.0.2.67"), "somebody"));

        // the other addresses of an IPv6 line do not help
        for i in 0..MAX_FAILS {
            record(ip(&format!("2001:db8:1:2::{i}")), "lock", false);
        }
        assert!(locked(ip("2001:db8:1:2:3:4:5:6"), "lock"));
        assert!(!locked(ip("2001:db8:1:3::1"), "lock"));
        // a correct password starts again
        record(ip("2001:db8:1:2::9"), "lock", true);
        assert!(!locked(ip("2001:db8:1:2::1"), "lock"));
    }

    #[test]
    fn from_outside_only_with_two_factor() {
        let db = Db::open_memory();
        let id = db.create_user("out", "geheim123").unwrap();
        let (home, outside) = (ip("192.168.7.7"), ip("198.51.100.7"));
        assert_eq!(db.check_login(home, "out", "geheim123", "").unwrap(), Login::Ok(id, String::new()));
        assert_eq!(db.check_login(outside, "out", "geheim123", "").unwrap(), Login::Wrong);

        let recovery = crate::two_factor::tests::switch_on(&db, id);
        // the code is asked for everywhere, also at home
        for client in [home, outside] {
            assert_eq!(db.check_login(client, "out", "falsch", "").unwrap(), Login::Wrong);
            assert_eq!(db.check_login(client, "out", "geheim123", "").unwrap(), Login::NeedsCode);
            assert_eq!(db.check_login(client, "out", "geheim123", "000000x").unwrap(), Login::WrongCode);
        }
        assert_eq!(db.check_login(outside, "out", "falsch", &recovery[0]).unwrap(), Login::Wrong);
        assert!(matches!(db.check_login(outside, "out", "geheim123", &recovery[0]).unwrap(), Login::Ok(..)), "not used up with a wrong password");
    }

    #[test]
    fn wrong_codes_count_like_wrong_passwords() {
        let db = Db::open_memory();
        let id = db.create_user("codes", "geheim123").unwrap();
        crate::two_factor::tests::switch_on(&db, id);
        let bad = ip("198.51.100.8");
        for _ in 0..MAX_FAILS {
            // the right password in between does not start the count again
            assert_eq!(db.check_login(bad, "codes", "geheim123", "").unwrap(), Login::NeedsCode);
            assert_eq!(db.check_login(bad, "codes", "geheim123", "123").unwrap(), Login::WrongCode);
        }
        assert_eq!(db.check_login(bad, "codes", "geheim123", "").unwrap(), Login::Locked);
    }

    #[test]
    fn devices_and_password_again() {
        let db = Db::open_memory();
        let id = db.create_user("niklas", "geheim123").unwrap();
        let other = db.create_user("other", "geheim123").unwrap();
        let (pc, phone) = (db.create_session(id, "PC", ip("10.0.0.5")).unwrap(), db.create_session(id, "Phone", ip("198.51.100.9")).unwrap());
        let list = db.devices(id, &pc).unwrap();
        assert_eq!(list.len(), 2);
        let lost = list.iter().find(|d| !d.current).unwrap();
        assert_eq!((lost.agent.as_str(), lost.address.as_str(), &lost.last_used), ("Phone", "198.51.100.9", &now()[..10].to_string()));
        assert!(db.end_device(other, &lost.id).is_err(), "only your own");
        db.end_device(id, &lost.id).unwrap();
        assert_eq!((db.session_user(&phone), db.session_user(&pc)), (None, Some((id, true))));

        // the password counts for some minutes, then it is needed again
        let entered = |minutes: i64| {
            db.c().execute("UPDATE sessions SET confirmed = ?1", params![from_now(-chrono::Duration::minutes(minutes))]).unwrap();
            db.session_user(&pc).unwrap().1
        };
        assert!(entered(CONFIRMED_MINUTES - 1));
        assert!(!entered(CONFIRMED_MINUTES + 1));
        db.confirm_session(&pc).unwrap();
        assert_eq!(db.session_user(&pc), Some((id, true)));
        // sessions from before this existed
        db.c().execute("UPDATE sessions SET confirmed = ''", []).unwrap();
        assert_eq!(db.session_user(&pc), Some((id, false)));
    }

    #[test]
    fn only_one_first_user() {
        let db = std::sync::Arc::new(Db::open_memory());
        let tries: Vec<_> = (0..4)
            .map(|i| {
                let db = db.clone();
                std::thread::spawn(move || db.create_first_user(&format!("user{i}"), "geheim123").unwrap())
            })
            .collect();
        let created = tries.into_iter().filter_map(|t| t.join().unwrap()).count();
        assert_eq!((created, db.users().unwrap().len()), (1, 1));
    }

    #[test]
    fn migrates_config_login_and_shop_token() {
        let db = Db::open_memory();
        let mut shop = db.shop_settings();
        shop.token = "alt123".into();
        db.save_shop_settings(&shop).unwrap();
        db.migrate_auth("admin", "pw");
        assert_eq!(db.users().unwrap()[0].username, "admin");
        assert!(matches!(db.check_login(ip("10.1.0.1"), "admin", "pw", "").unwrap(), Login::Ok(..)));
        assert_eq!(db.check_api_token("alt123").map(|t| t.1), Some("shop".into()));
        assert!(db.shop_settings().token.is_empty());
    }
}
