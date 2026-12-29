//! Two-factor authentication: after the password, the login also asks for a code from an
//! authenticator app (TOTP, RFC 6238). Recovery codes stand in for a lost phone.
//!
//! - Users switch it on themselves (Einstellungen → Benutzer). From outside the own network
//!   nobody gets in without it, see `Db::check_login`.
//! - Every code works once. After `MAX_CODE_FAILS` wrong ones in a row only a recovery code
//!   helps, whatever address they came from: whoever gets to try codes knows the password.

use crate::auth::{random, sha, Login};
use crate::db::{Db, DbResult};
use crate::sql::params;
use qrcodegen::{QrCode, QrCodeEcc};
use ring::hmac;
use serde::Serialize;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS recovery_codes (
    user_id   INTEGER NOT NULL,
    code_hash TEXT NOT NULL,
    PRIMARY KEY (user_id, code_hash)
);
"#;

pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    // secret shared with the app (base32), empty = switched off
    ("users", "totp", "TEXT NOT NULL DEFAULT ''"),
    // time step of the last code used
    ("users", "totp_step", "INTEGER NOT NULL DEFAULT 0"),
    // wrong codes since the last login
    ("users", "code_fails", "INTEGER NOT NULL DEFAULT 0"),
];

/// A code is valid for 30 seconds, and one step longer in both directions: clocks differ.
const STEP_SECONDS: i64 = 30;
const SECRET_BYTES: usize = 20;
/// The chance to guess a code with that many tries is about 1 in 16,000.
const MAX_CODE_FAILS: i64 = 20;
const RECOVERY_CODES: usize = 10;

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
/// For the recovery codes: no letters that look like digits.
const READABLE: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn base32(data: &[u8]) -> String {
    let (mut out, mut buf, mut bits) = (String::new(), 0u32, 0);
    for b in data {
        buf = buf << 8 | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[(buf >> bits & 31) as usize] as char);
        }
    }
    out
}

fn unbase32(s: &str) -> Option<Vec<u8>> {
    let (mut out, mut buf, mut bits) = (Vec::new(), 0u32, 0);
    for c in s.bytes() {
        buf = buf << 5 | BASE32.iter().position(|b| *b == c)? as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// The code of a time step.
fn code_at(secret: &[u8], step: i64) -> String {
    // SHA-1 because many apps know nothing else; in an HMAC it is still fine
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let mac = hmac::sign(&key, &step.to_be_bytes());
    let mac = mac.as_ref();
    let at = usize::from(mac[19] & 15);
    let n = u32::from_be_bytes([mac[at] & 0x7f, mac[at + 1], mac[at + 2], mac[at + 3]]);
    format!("{:06}", n % 1_000_000)
}

/// The time step a code belongs to, if it is valid at `now` and newer than the step `last`.
fn valid_step(secret: &[u8], code: &str, last: i64, now: i64) -> Option<i64> {
    let step = now / STEP_SECONDS;
    (step - 1..=step + 1).find(|s| *s > last && code_at(secret, *s) == code)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Code as typed: without spaces and dashes; O, I and L are digits in recovery codes.
fn plain(code: &str) -> String {
    let code = code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase());
    code.map(|c| match c {
        'O' => '0',
        'I' | 'L' => '1',
        c => c,
    })
    .collect()
}

fn recovery_code() -> DbResult<String> {
    let c: String = random(10)?.iter().map(|b| READABLE[usize::from(b & 31)] as char).collect();
    Ok(format!("{}-{}", &c[..5], &c[5..]))
}

/// What the app needs: the secret to type in, the same as link and as QR code (SVG).
#[derive(Debug, Serialize)]
pub struct Setup {
    pub secret: String,
    pub link: String,
    pub qr: String,
}

/// A new secret. It counts only after `enable_two_factor` got a code for it.
pub fn setup(username: &str) -> DbResult<Setup> {
    let secret = base32(&random(SECRET_BYTES)?);
    let name: String = username
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    let link = format!("otpauth://totp/Layra:{name}?secret={secret}&issuer=Layra");
    let code = QrCode::encode_text(&link, QrCodeEcc::Medium).map_err(err)?;
    let mut path = String::new();
    for y in 0..code.size() {
        for x in (0..code.size()).filter(|x| code.get_module(*x, y)) {
            path += &format!("M{} {}h1v1h-1z", x + 4, y + 4); // with the white margin scanners need
        }
    }
    let qr = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {0} {0}\" shape-rendering=\"crispEdges\"><path fill=\"#fff\" d=\"M0 0h{0}v{0}H0z\"/><path d=\"{path}\"/></svg>",
        code.size() + 8
    );
    Ok(Setup { secret, link, qr })
}

impl Db {
    /// Switches it on (or moves it to another phone) if the code fits: then the app has the
    /// secret and the clocks agree. Returns the recovery codes, which are shown only once.
    pub fn enable_two_factor(&self, user: i64, secret: &str, code: &str) -> DbResult<Vec<String>> {
        let key = unbase32(secret).filter(|k| k.len() == SECRET_BYTES).ok_or("Ungültiger Schlüssel")?;
        let step = valid_step(&key, &plain(code), 0, now())
            .ok_or("Der Code stimmt nicht. Nimm den, den die App gerade anzeigt, und prüfe, ob die Uhrzeit auf Handy und Server stimmt.")?;
        self.c()
            .execute("UPDATE users SET totp = ?2, totp_step = ?3, code_fails = 0 WHERE id = ?1", params![user, secret, step])
            .map_err(err)?;
        self.new_recovery_codes(user)
    }

    pub fn disable_two_factor(&self, user: i64) -> DbResult<()> {
        self.atomic(|| {
            let c = self.c();
            c.execute("UPDATE users SET totp = '', code_fails = 0 WHERE id = ?1", params![user]).map_err(err)?;
            c.execute("DELETE FROM recovery_codes WHERE user_id = ?1", params![user]).map_err(err)?;
            Ok(())
        })
    }

    /// Replaces the recovery codes.
    pub fn new_recovery_codes(&self, user: i64) -> DbResult<Vec<String>> {
        let codes = (0..RECOVERY_CODES).map(|_| recovery_code()).collect::<DbResult<Vec<_>>>()?;
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("DELETE FROM recovery_codes WHERE user_id = ?1", params![user]).map_err(err)?;
        for code in &codes {
            tx.execute("INSERT INTO recovery_codes (user_id, code_hash) VALUES (?1, ?2)", params![user, sha(&plain(code))]).map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(codes)
    }

    /// The step after the correct password: a code from the app or a recovery code.
    pub fn check_code(&self, user: i64, code: &str) -> DbResult<Login> {
        let code = plain(code);
        if code.is_empty() {
            return Ok(Login::NeedsCode);
        }
        let c = self.c(); // held until the end: no code works twice at the same time
        let (secret, last, fails): (String, i64, i64) = c
            .query_row("SELECT totp, totp_step, code_fails FROM users WHERE id = ?1", params![user], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(err)?;
        let from_app = code.len() == 6;
        if from_app && fails >= MAX_CODE_FAILS {
            return Ok(Login::CodesLocked);
        }
        let step = match unbase32(&secret) {
            Some(key) if from_app => valid_step(&key, &code, last, now()),
            _ => None,
        };
        let recovered = !from_app
            && c.execute("DELETE FROM recovery_codes WHERE user_id = ?1 AND code_hash = ?2", params![user, sha(&code)]).map_err(err)? > 0;
        let ok = step.is_some() || recovered;
        c.execute(
            "UPDATE users SET totp_step = ?2, code_fails = ?3 WHERE id = ?1",
            params![user, step.unwrap_or(last), if ok { 0 } else { fails + 1 }],
        )
        .map_err(err)?;
        if !ok {
            return Ok(Login::WrongCode);
        }

        let mut notice = Vec::new();
        if recovered {
            let left: i64 = c.query_row("SELECT COUNT(*) FROM recovery_codes WHERE user_id = ?1", params![user], |r| r.get(0)).map_err(err)?;
            notice.push(format!(
                "Dieser Ersatzcode ist jetzt verbraucht, du hast noch {left}. Neue Codes oder ein neues Handy richtest du unter Einstellungen → Benutzer ein."
            ));
        }
        if fails >= 3 {
            notice.push(format!(
                "Seit deiner letzten Anmeldung wurde {fails}-mal ein falscher Code eingegeben, und zwar mit deinem richtigen Passwort. Warst du das nicht, ändere dein Passwort."
            ));
        }
        Ok(Login::Ok(user, notice.join(" ")))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Switches it on for a user, returns the recovery codes.
    pub fn switch_on(db: &Db, user: i64) -> Vec<String> {
        let s = setup("niklas").unwrap();
        let code = code_at(&unbase32(&s.secret).unwrap(), now() / STEP_SECONDS);
        db.enable_two_factor(user, &s.secret, &code).unwrap()
    }

    fn with_two_factor() -> (Db, i64, Vec<String>) {
        let db = Db::open_memory();
        let id = db.create_user("niklas", "geheim123").unwrap();
        let codes = switch_on(&db, id);
        (db, id, codes)
    }

    /// The next code the app shows.
    fn next_code(db: &Db, user: i64) -> String {
        let (secret, last): (String, i64) =
            db.c().query_row("SELECT totp, totp_step FROM users WHERE id = ?1", params![user], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        code_at(&unbase32(&secret).unwrap(), last + 1)
    }

    #[test]
    fn codes_like_the_rfc() {
        // RFC 6238, appendix B (the last six of eight digits)
        let key = b"12345678901234567890";
        for (time, code) in [(59, "287082"), (1111111109, "081804"), (1234567890, "005924"), (20000000000, "353130")] {
            assert_eq!(code_at(key, time / 30), code);
        }
        assert_eq!(base32(key), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(unbase32("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap(), key);
        assert_eq!(unbase32("GEZ1"), None);
    }

    #[test]
    fn valid_for_a_short_time_only() {
        let key = b"12345678901234567890";
        let now = 1_800_000_010;
        let step = now / 30;
        for (offset, ok) in [(-2, false), (-1, true), (0, true), (1, true), (2, false)] {
            assert_eq!(valid_step(key, &code_at(key, step + offset), 0, now), ok.then_some(step + offset), "{offset}");
        }
        assert_eq!(valid_step(key, &code_at(key, step), step, now), None, "used already");
    }

    #[test]
    fn setup_for_the_app() {
        let s = setup("niklas@example.org").unwrap();
        assert_eq!(s.secret.len(), 32);
        assert_eq!(s.link, format!("otpauth://totp/Layra:niklas%40example%2Eorg?secret={}&issuer=Layra", s.secret));
        assert!(s.qr.starts_with("<svg") && s.qr.contains("M4 4h1v1h-1z"), "corner of the QR code");
        assert_ne!(setup("x").unwrap().secret, s.secret);

        let db = Db::open_memory();
        let id = db.create_user("niklas", "geheim123").unwrap();
        assert!(db.enable_two_factor(id, &s.secret, "000000x").is_err());
        assert!(db.enable_two_factor(id, "AAAA", "123456").is_err());
        assert!(!db.user(id).unwrap().two_factor, "wrong code: still off");
    }

    #[test]
    fn every_code_works_once() {
        let (db, id, codes) = with_two_factor();
        assert_eq!(codes.len(), RECOVERY_CODES);
        assert_eq!((db.user(id).unwrap().two_factor, db.user(id).unwrap().recovery_codes), (true, 10));
        assert_eq!(db.check_code(id, " ").unwrap(), Login::NeedsCode);
        let code = next_code(&db, id);
        assert_eq!(db.check_code(id, &format!("{} {}", &code[..3], &code[3..])).unwrap(), Login::Ok(id, String::new()));
        assert_eq!(db.check_code(id, &code).unwrap(), Login::WrongCode, "seen by somebody and typed again");

        // recovery codes also in small letters and without the dash
        assert!(matches!(db.check_code(id, &codes[0].to_lowercase().replace('-', "")).unwrap(), Login::Ok(_, n) if n.contains("noch 9")));
        assert_eq!(db.check_code(id, &codes[0]).unwrap(), Login::WrongCode);
        let new = db.new_recovery_codes(id).unwrap();
        assert_eq!(db.check_code(id, &codes[1]).unwrap(), Login::WrongCode, "replaced");
        assert!(matches!(db.check_code(id, &new[1]).unwrap(), Login::Ok(..)));

        db.disable_two_factor(id).unwrap();
        assert_eq!((db.user(id).unwrap().two_factor, db.user(id).unwrap().recovery_codes), (false, 0));
    }

    #[test]
    fn guessing_codes_ends() {
        let (db, id, codes) = with_two_factor();
        for _ in 0..MAX_CODE_FAILS {
            assert_eq!(db.check_code(id, "abc123").unwrap(), Login::WrongCode);
        }
        let code = next_code(&db, id);
        assert_eq!(db.check_code(id, &code).unwrap(), Login::CodesLocked);
        // the owner gets in with a recovery code and learns about it
        assert!(matches!(db.check_code(id, &codes[0]).unwrap(), Login::Ok(_, n) if n.contains("20-mal")));
        assert_eq!(db.check_code(id, &code).unwrap(), Login::Ok(id, String::new()));
    }

    #[test]
    fn readable_codes() {
        let c = recovery_code().unwrap();
        assert_eq!((c.len(), &c[5..6]), (11, "-"));
        assert_eq!(plain(" oil-1x "), "0111X");
    }
}
