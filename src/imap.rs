//! Reads a mailbox over IMAP. Only what the inbox needs, and nothing that changes the mailbox:
//! it is opened read-only and no mail is marked as read.

use base64::Engine;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::rustls::{pki_types::ServerName, ClientConfig, RootCertStore};

/// Longest wait for the server.
const TIMEOUT: Duration = Duration::from_secs(60);
/// Longest line without literals.
const LINE_MAX: usize = 4 << 20;
/// Largest mail that is loaded with its attachments, larger ones come without text.
pub const MAIL_MAX: usize = 30 << 20;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
    pub host: String,
    pub port: u16,
    /// "tls" (port 993), "starttls" (port 143) or "none".
    pub security: String,
    pub username: String,
    pub password: String,
}

/// What the server says about the inbox.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mailbox {
    pub validity: u32,
    /// Id the next mail gets, 0 if the server does not say.
    pub next: u32,
}

pub enum Which {
    /// Arrived on this day or later.
    Since(chrono::NaiveDate),
    /// Newer than this id.
    After(u32),
    All,
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// One answer: its text, with every literal taken out and kept beside it.
#[derive(Debug, Default)]
struct Answer {
    text: String,
    literals: Vec<Vec<u8>>,
}

pub struct Imap {
    stream: Box<dyn Stream>,
    buf: Vec<u8>,
    tag: u32,
}

fn io(e: impl std::fmt::Display) -> String {
    format!("Verbindung zum Postfach: {e}")
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The number after `key` in an answer.
fn number_after(text: &str, key: &str) -> Option<u32> {
    let up = text.to_ascii_uppercase();
    let mut from = 0;
    while let Some(i) = up[from..].find(key) {
        let at = from + i;
        let whole = at == 0 || !up.as_bytes()[at - 1].is_ascii_alphanumeric();
        let rest = &up[at + key.len()..];
        if whole && rest.starts_with(' ') {
            let digits: String = rest.trim_start().chars().take_while(char::is_ascii_digit).collect();
            if let Ok(n) = digits.parse() {
                return Some(n);
            }
        }
        from = at + key.len();
    }
    None
}

/// With the same crypto as the mails that go out and all other connections of Layra.
#[allow(deprecated)]
async fn tls(host: &str, tcp: TcpStream) -> Result<Box<dyn Stream>, String> {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(io)?.with_root_certificates(roots).with_no_client_auth();
    let name = ServerName::try_from(host.to_string()).map_err(|_| format!("Ungültiger IMAP-Server: {host}"))?;
    let s = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp).await.map_err(|e| format!("Verschlüsselte Verbindung zu {host}: {e}"))?;
    Ok(Box::new(s))
}

impl Imap {
    /// Connects, signs in and opens the inbox for reading.
    pub async fn open(a: &Account) -> Result<(Imap, Mailbox), String> {
        tokio::time::timeout(TIMEOUT, Self::sign_in(a)).await.map_err(|_| format!("{} antwortet nicht", a.host))?
    }

    async fn sign_in(a: &Account) -> Result<(Imap, Mailbox), String> {
        let host = a.host.trim();
        let mut tcp = TcpStream::connect((host, a.port)).await.map_err(|e| format!("{host}:{} ist nicht erreichbar: {e}", a.port))?;
        if a.security == "starttls" {
            start_tls(&mut tcp).await?;
        }
        let stream: Box<dyn Stream> = if a.security == "none" { Box::new(tcp) } else { tls(host, tcp).await? };
        let mut c = Imap { stream, buf: Vec::new(), tag: 0 };
        if a.security != "starttls" {
            c.greeting().await?;
        }
        let refused = |e: String| format!("Das Postfach nimmt Benutzername oder Passwort nicht an ({e})");
        if format!("{}{}", a.username, a.password).chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
            c.command(&format!("LOGIN {} {}", quoted(&a.username), quoted(&a.password))).await.map_err(refused)?;
        } else {
            let secret = base64::engine::general_purpose::STANDARD.encode(format!("\0{}\0{}", a.username, a.password));
            c.authenticate(&secret).await.map_err(refused)?;
        }
        let mut b = Mailbox::default();
        for l in c.command("EXAMINE INBOX").await? {
            b.validity = number_after(&l.text, "UIDVALIDITY").unwrap_or(b.validity);
            b.next = number_after(&l.text, "UIDNEXT").unwrap_or(b.next);
        }
        Ok((c, b))
    }

    /// Ids of the mails, oldest first.
    pub async fn search(&mut self, which: Which) -> Result<Vec<u32>, String> {
        let (what, above) = match which {
            Which::Since(d) => (format!("SINCE {}", d.format("%-d-%b-%Y")), 0),
            Which::After(uid) => (format!("UID {}:*", uid.saturating_add(1)), uid),
            Which::All => ("ALL".into(), 0),
        };
        let mut ids: Vec<u32> = Vec::new();
        for l in self.timed(&format!("UID SEARCH {what}")).await? {
            let up = l.text.to_ascii_uppercase();
            if let Some(list) = up.strip_prefix("* SEARCH") {
                // "5:*" also finds the newest mail when it is older than 5
                ids.extend(list.split_whitespace().filter_map(|n| n.parse::<u32>().ok()).filter(|n| *n > above));
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// The mail as it was sent, and whether it is complete: of a huge one only the header comes.
    /// None if it is gone.
    pub async fn fetch(&mut self, uid: u32) -> Result<Option<(Vec<u8>, bool)>, String> {
        let size = self.timed(&format!("UID FETCH {uid} (UID RFC822.SIZE)")).await?.iter().find_map(|l| number_after(&l.text, "RFC822.SIZE"));
        let Some(size) = size else { return Ok(None) };
        let whole = size as usize <= MAIL_MAX;
        let part = if whole { "BODY.PEEK[]" } else { "BODY.PEEK[HEADER]" };
        let answers = self.timed(&format!("UID FETCH {uid} (UID {part})")).await?;
        let mail = answers.into_iter().find(|l| number_after(&l.text, "UID") == Some(uid) && !l.literals.is_empty());
        Ok(mail.and_then(|l| l.literals.into_iter().next()).map(|m| (m, whole)))
    }

    pub async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(5), self.command("LOGOUT")).await;
    }

    async fn greeting(&mut self) -> Result<(), String> {
        let l = self.answer().await?;
        if l.text.to_ascii_uppercase().starts_with("* OK") { Ok(()) } else { Err(format!("Der Server ist kein Postfach oder lehnt ab: {}", l.text.trim())) }
    }

    async fn timed(&mut self, command: &str) -> Result<Vec<Answer>, String> {
        tokio::time::timeout(TIMEOUT, self.command(command)).await.map_err(|_| "Das Postfach antwortet nicht".to_string())?
    }

    async fn send(&mut self, line: &str) -> Result<(), String> {
        self.stream.write_all(format!("{line}\r\n").as_bytes()).await.map_err(io)?;
        self.stream.flush().await.map_err(io)
    }

    fn next_tag(&mut self) -> String {
        self.tag += 1;
        format!("L{}", self.tag)
    }

    /// Sends a command and returns the answers to it.
    async fn command(&mut self, command: &str) -> Result<Vec<Answer>, String> {
        let tag = self.next_tag();
        self.send(&format!("{tag} {command}")).await?;
        self.until(&tag).await
    }

    async fn authenticate(&mut self, secret: &str) -> Result<(), String> {
        let tag = self.next_tag();
        self.send(&format!("{tag} AUTHENTICATE PLAIN")).await?;
        let l = self.answer().await?;
        if !l.text.starts_with('+') {
            return Err(l.text.trim().to_string());
        }
        self.send(secret).await?;
        self.until(&tag).await.map(|_| ())
    }

    async fn until(&mut self, tag: &str) -> Result<Vec<Answer>, String> {
        let mut list = Vec::new();
        loop {
            let l = self.answer().await?;
            match l.text.strip_prefix(tag).and_then(|r| r.strip_prefix(' ')) {
                Some(r) if r.to_ascii_uppercase().starts_with("OK") => return Ok(list),
                Some(r) => return Err(r.trim().to_string()),
                None => list.push(l),
            }
        }
    }

    async fn more(&mut self) -> Result<(), String> {
        let mut chunk = [0u8; 16 * 1024];
        match self.stream.read(&mut chunk).await.map_err(io)? {
            0 => Err("Das Postfach hat die Verbindung getrennt".into()),
            n => {
                self.buf.extend_from_slice(&chunk[..n]);
                Ok(())
            }
        }
    }

    async fn answer(&mut self) -> Result<Answer, String> {
        let mut a = Answer::default();
        loop {
            let mut seen = 0;
            let end = loop {
                if let Some(i) = self.buf[seen..].iter().position(|b| *b == b'\n') {
                    break seen + i;
                }
                seen = self.buf.len();
                if seen + a.text.len() > LINE_MAX {
                    return Err("Das Postfach schickt zu lange Zeilen".into());
                }
                self.more().await?;
            };
            let line: Vec<u8> = self.buf.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            let literal = line.strip_suffix('}').and_then(|l| l.rsplit_once('{')).and_then(|(before, n)| Some((before, n.parse::<usize>().ok()?)));
            let Some((before, n)) = literal else {
                a.text += line;
                return Ok(a);
            };
            if n > MAIL_MAX + (1 << 20) || a.literals.len() >= 100 {
                return Err("Das Postfach schickt eine zu große Antwort".into());
            }
            while self.buf.len() < n {
                self.more().await?;
            }
            a.text += before;
            a.literals.push(self.buf.drain(..n).collect());
        }
    }
}

/// Greeting and STARTTLS, byte by byte: nothing that comes before the encryption may count later.
async fn start_tls(tcp: &mut TcpStream) -> Result<(), String> {
    async fn line(tcp: &mut TcpStream) -> Result<String, String> {
        let mut l = Vec::new();
        while !l.ends_with(b"\n") && l.len() < 8192 {
            l.push(tcp.read_u8().await.map_err(io)?);
        }
        Ok(String::from_utf8_lossy(&l).trim().to_string())
    }
    line(tcp).await?;
    tcp.write_all(b"S STARTTLS\r\n").await.map_err(io)?;
    loop {
        let l = line(tcp).await?;
        if let Some(r) = l.strip_prefix("S ") {
            return if r.to_ascii_uppercase().starts_with("OK") { Ok(()) } else { Err(format!("Der Server kann kein STARTTLS: {r}")) };
        }
    }
}
