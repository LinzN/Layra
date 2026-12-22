//! YAML configuration (`config.yml`). Only connection settings live here;
//! everything cost-related is edited in the web UI and stored in the database.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub web: WebConfig,
    pub mqtt: MqttConfig,
    /// AnkerMake / eufyMake printers via eufymake2mqtt (same broker).
    pub eufymake: EufyMakeConfig,
    /// Path of the SQLite database file. With `postgres` set, it is only read once: an
    /// existing file there is imported into an empty PostgreSQL database.
    pub database: String,
    /// PostgreSQL connection, e.g. `host=/var/run/postgresql user=layra dbname=layra` or
    /// `postgres://layra:secret@db.example/layra`. Empty = SQLite.
    pub postgres: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub bind: String,
    pub port: u16,
    /// Addresses of reverse proxies outside the own network. Only from them (and from private
    /// addresses) Layra takes the visitor's address in `X-Forwarded-For`.
    #[serde(rename = "trustedProxies")]
    pub trusted_proxies: Vec<String>,
    /// Only read once: becomes the first Layra user if there is none yet (users are managed
    /// in the web interface since 2.9).
    pub username: String,
    pub password: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    #[serde(rename = "clientId")]
    pub client_id: String,
    /// Must match `mqtt.baseTopic` of snapmaker2mqtt.
    #[serde(rename = "baseTopic")]
    pub base_topic: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            web: WebConfig::default(),
            mqtt: MqttConfig::default(),
            eufymake: EufyMakeConfig::default(),
            database: "layra.db".into(),
            postgres: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct EufyMakeConfig {
    pub enabled: bool,
    /// Must match `mqtt.publishTopic` of eufymake2mqtt; `{serial}` is the printer.
    pub topic: String,
}

impl Default for EufyMakeConfig {
    fn default() -> Self {
        Self { enabled: true, topic: "eufymake2mqtt/printers/{serial}/data".into() }
    }
}

impl Default for WebConfig {
    fn default() -> Self {
        Self { bind: "0.0.0.0".into(), port: 8090, trusted_proxies: Vec::new(), username: "admin".into(), password: String::new() }
    }
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 1883,
            username: String::new(),
            password: String::new(),
            client_id: "layra".into(),
            base_topic: "snapmaker2mqtt".into(),
        }
    }
}

impl Config {
    /// Load the config; writes a default file if it does not exist yet.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            let cfg = Config::default();
            let yaml = serde_norway::to_string(&cfg).map_err(|e| e.to_string())?;
            std::fs::write(path, yaml).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            tracing::info!("created default config at {}", path.display());
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let cfg: Config = serde_norway::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))?;
        // Entries added in newer versions are written into the file, when Layra may write it (the
        // package does it with `--update-config` on every update; the service itself may not write /etc).
        match cfg.complete_text(&text) {
            Ok(Some((new, added))) => match std::fs::write(path, new) {
                Ok(()) => tracing::info!("{}: ergänzt um {}", path.display(), added.join(", ")),
                Err(_) => tracing::info!(
                    "{}: es fehlen {} (es gelten die Standardwerte). Ergänzen mit: sudo layra --config {} --update-config",
                    path.display(),
                    added.join(", "),
                    path.display()
                ),
            },
            Ok(None) => {}
            Err(e) => tracing::warn!("{}: fehlende Einträge nicht ergänzt: {e}", path.display()),
        }
        Ok(cfg)
    }

    /// `layra --update-config`: writes the missing entries into the file. Returns what was added.
    pub fn update_file(path: &Path) -> Result<Vec<String>, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let cfg: Config = serde_norway::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))?;
        match cfg.complete_text(&text)? {
            Some((new, added)) => {
                std::fs::write(path, new).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                Ok(added)
            }
            None => Ok(Vec::new()),
        }
    }

    /// The config file with the entries it lacks (sections, and keys within a section) added with their
    /// current (default) values; everything in the file, comments included, stays as it is. None: nothing
    /// is missing. `postgres` is never added: the package adds it when it sets up PostgreSQL.
    pub fn complete_text(&self, text: &str) -> Result<Option<(String, Vec<String>)>, String> {
        use serde_norway::{Mapping, Value};
        let file: Value = serde_norway::from_str(text).map_err(|e| e.to_string())?;
        let file = match file {
            Value::Mapping(m) => m,
            Value::Null => Mapping::new(),
            _ => return Err("die Datei ist keine YAML-Zuordnung".into()),
        };
        let Value::Mapping(full) = serde_norway::to_value(self).map_err(|e| e.to_string())? else { return Ok(None) };
        let block = |k: &Value, v: &Value| -> Result<String, String> {
            let mut m = Mapping::new();
            m.insert(k.clone(), v.clone());
            serde_norway::to_string(&m).map_err(|e| e.to_string())
        };
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let mut appended = String::new();
        let mut added = Vec::new();
        for (k, v) in &full {
            let Some(name) = k.as_str() else { continue };
            if name == "postgres" {
                continue;
            }
            match file.get(k) {
                None => {
                    appended += &block(k, v)?;
                    added.push(name.to_string());
                }
                Some(Value::Mapping(have)) => {
                    let Value::Mapping(want) = v else { continue };
                    let missing: Vec<(&Value, &Value)> = want.iter().filter(|(k2, _)| !have.contains_key(*k2)).collect();
                    if missing.is_empty() {
                        continue;
                    }
                    // the section: its header line up to the next top-level line
                    let head = lines
                        .iter()
                        .position(|l| l.strip_prefix(name).is_some_and(|r| r.trim_start().starts_with(':')) && !l.starts_with(' '))
                        .ok_or_else(|| format!("Abschnitt {name} nicht gefunden"))?;
                    if lines[head].split_once(':').is_some_and(|(_, r)| !r.trim().is_empty() && !r.trim().starts_with('#')) {
                        return Err(format!("Abschnitt {name} steht in einer Zeile, bitte von Hand ergänzen"));
                    }
                    let mut last = head;
                    let mut indent = String::from("  ");
                    let mut found_indent = false;
                    for (i, l) in lines.iter().enumerate().skip(head + 1) {
                        if l.trim().is_empty() || l.trim_start().starts_with('#') {
                            continue;
                        }
                        if !l.starts_with(' ') && !l.starts_with('\t') {
                            break;
                        }
                        if !found_indent {
                            indent = l[..l.len() - l.trim_start().len()].to_string();
                            found_indent = true;
                        }
                        last = i;
                    }
                    let mut new_lines = Vec::new();
                    for (k2, v2) in missing {
                        for l in block(k2, v2)?.lines() {
                            new_lines.push(format!("{indent}{l}"));
                        }
                        added.push(format!("{name}.{}", k2.as_str().unwrap_or("?")));
                    }
                    lines.splice(last + 1..last + 1, new_lines);
                }
                Some(_) => {}
            }
        }
        if added.is_empty() {
            return Ok(None);
        }
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        out += &appended;
        Ok(Some((out, added)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_entries_are_added_and_the_rest_stays() {
        let text = "web:\n  bind: 127.0.0.1 # nur lokal\n  port: 9000\nmqtt:\n  host: broker\n# eigener Kommentar\n# postgres: \"host=x\"\ndatabase: x.db\n";
        let cfg: Config = serde_norway::from_str(text).unwrap();
        let (new, added) = cfg.complete_text(text).unwrap().unwrap();
        assert!(added.contains(&"web.username".to_string()) && added.contains(&"mqtt.clientId".to_string()) && added.contains(&"eufymake".to_string()), "{added:?}");
        assert!(!added.iter().any(|a| a == "postgres"), "postgres is left to the package");
        assert!(new.starts_with("web:\n  bind: 127.0.0.1 # nur lokal\n  port: 9000\n  trustedProxies: []\n  username: admin\n"), "{new}");
        assert!(new.contains("# eigener Kommentar\n# postgres: \"host=x\"\ndatabase: x.db\n"), "{new}");
        let again: Config = serde_norway::from_str(&new).unwrap();
        assert_eq!((again.web.bind.as_str(), again.web.port, again.mqtt.host.as_str(), again.database.as_str()), ("127.0.0.1", 9000, "broker", "x.db"));
        assert!(again.complete_text(&new).unwrap().is_none(), "complete now");
    }
}
