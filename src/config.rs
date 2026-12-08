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
        Self { bind: "0.0.0.0".into(), port: 8090, username: "admin".into(), password: String::new() }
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
        serde_norway::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))
    }
}
