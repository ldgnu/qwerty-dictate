//! Configuration and filesystem paths.

use crate::json::{self, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceMode {
    Auto,
    Default,
    Bluetooth,
}

impl SourceMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceMode::Auto => "auto",
            SourceMode::Default => "default",
            SourceMode::Bluetooth => "bluetooth",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(SourceMode::Auto),
            "default" => Ok(SourceMode::Default),
            "bluetooth" => Ok(SourceMode::Bluetooth),
            other => Err(format!(
                "invalid source {other:?}: expected auto, default or bluetooth"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteMode {
    Type,
    CtrlV,
    Clipboard,
    None,
}

impl PasteMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            PasteMode::Type => "type",
            PasteMode::CtrlV => "ctrl-v",
            PasteMode::Clipboard => "clipboard",
            PasteMode::None => "none",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "type" => Ok(PasteMode::Type),
            "ctrl-v" => Ok(PasteMode::CtrlV),
            "clipboard" => Ok(PasteMode::Clipboard),
            "none" => Ok(PasteMode::None),
            other => Err(format!(
                "invalid paste {other:?}: expected type, ctrl-v, clipboard or none"
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub lang: String,
    pub source: SourceMode,
    pub paste: PasteMode,
    pub max_seconds: u64,
    pub models_dir: Option<PathBuf>,
    pub model: String,
    pub beam: Option<usize>,
    pub partial_file: Option<PathBuf>,
    pub threads: Option<usize>,
    pub notify: bool,
    pub live: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            lang: "es".to_string(),
            source: SourceMode::Auto,
            paste: PasteMode::Type,
            max_seconds: 120,
            models_dir: None,
            model: "en-es-it-pt".to_string(),
            beam: None,
            partial_file: None,
            threads: None,
            notify: true,
            live: false,
        }
    }
}

impl Config {
    pub fn from_json_str(input: &str) -> Result<Config, String> {
        let value = json::parse(input)?;
        if value.as_object().is_none() {
            return Err("config: expected a JSON object".to_string());
        }
        let mut cfg = Config::default();
        if let Some(v) = value.get("lang") {
            let s = v.as_str().ok_or("config: lang must be a string")?;
            if s.trim().is_empty() {
                return Err("config: lang must not be empty".to_string());
            }
            cfg.lang = s.trim().to_string();
        }
        if let Some(v) = value.get("source") {
            let s = v.as_str().ok_or("config: source must be a string")?;
            cfg.source = SourceMode::parse(s)?;
        }
        if let Some(v) = value.get("paste") {
            let s = v.as_str().ok_or("config: paste must be a string")?;
            cfg.paste = PasteMode::parse(s)?;
        }
        if let Some(v) = value.get("max_seconds") {
            let n = v
                .as_u64()
                .ok_or("config: max_seconds must be a positive integer")?;
            if n == 0 {
                return Err("config: max_seconds must be > 0".to_string());
            }
            cfg.max_seconds = n;
        }
        if let Some(v) = value.get("model") {
            let s = v.as_str().ok_or("config: model must be a string")?;
            if s.trim().is_empty() {
                return Err("config: model must not be empty".to_string());
            }
            cfg.model = s.trim().to_string();
        }
        if let Some(v) = value.get("models_dir") {
            cfg.models_dir = optional_path(v, "models_dir")?;
        }
        if let Some(v) = value.get("partial_file") {
            cfg.partial_file = optional_path(v, "partial_file")?;
        }
        if let Some(v) = value.get("beam")
            && !v.is_null()
        {
            let n = v.as_u64().ok_or("config: beam must be an integer")?;
            if n == 0 {
                return Err("config: beam must be > 0".to_string());
            }
            cfg.beam = Some(n as usize);
        }
        if let Some(v) = value.get("threads")
            && !v.is_null()
        {
            let n = v.as_u64().ok_or("config: threads must be an integer")?;
            if n == 0 {
                return Err("config: threads must be > 0".to_string());
            }
            cfg.threads = Some(n as usize);
        }
        if let Some(v) = value.get("notify") {
            cfg.notify = v.as_bool().ok_or("config: notify must be a boolean")?;
        }
        if let Some(v) = value.get("live") {
            cfg.live = v.as_bool().ok_or("config: live must be a boolean")?;
        }
        Ok(cfg)
    }

    pub fn to_json(&self) -> Value {
        let opt_path = |p: &Option<PathBuf>| match p {
            Some(p) => Value::String(p.to_string_lossy().into_owned()),
            None => Value::Null,
        };
        Value::object(vec![
            ("lang", Value::String(self.lang.clone())),
            ("source", Value::String(self.source.as_str().to_string())),
            ("paste", Value::String(self.paste.as_str().to_string())),
            ("max_seconds", Value::Number(self.max_seconds as f64)),
            ("model", Value::String(self.model.clone())),
            (
                "beam",
                match self.beam {
                    Some(b) => Value::Number(b as f64),
                    None => Value::Null,
                },
            ),
            ("models_dir", opt_path(&self.models_dir)),
            ("partial_file", opt_path(&self.partial_file)),
            (
                "threads",
                match self.threads {
                    Some(t) => Value::Number(t as f64),
                    None => Value::Null,
                },
            ),
            ("notify", Value::Bool(self.notify)),
            ("live", Value::Bool(self.live)),
        ])
    }

    pub fn models_dir(&self, paths: &Paths) -> PathBuf {
        self.models_dir
            .clone()
            .unwrap_or_else(|| paths.models_dir.clone())
    }

    pub fn partial_file(&self, paths: &Paths) -> PathBuf {
        self.partial_file
            .clone()
            .unwrap_or_else(|| paths.state_dir.join("partial.txt"))
    }
}

fn optional_path(v: &Value, field: &str) -> Result<Option<PathBuf>, String> {
    if v.is_null() {
        return Ok(None);
    }
    let s = v
        .as_str()
        .ok_or_else(|| format!("config: {field} must be a string or null"))?;
    if s.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(s)))
}

#[derive(Clone, Debug)]
pub struct Paths {
    #[allow(dead_code)]
    pub home: PathBuf,
    pub config_file: PathBuf,
    pub state_dir: PathBuf,
    pub models_dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let config_base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let state_base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/state"));
        let data_base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        Paths {
            home,
            config_file: config_base.join("qwerty-dictate/config.json"),
            state_dir: state_base.join("qwerty-dictate"),
            models_dir: data_base.join("qwerty-dictate/models"),
        }
    }

    pub fn with_config_file(mut self, path: PathBuf) -> Self {
        self.config_file = path;
        self
    }

    pub fn session_file(&self) -> PathBuf {
        self.state_dir.join("session.json")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.state_dir.join("lock")
    }

    pub fn command_file(&self) -> PathBuf {
        self.state_dir.join("command")
    }

    pub fn last_file(&self) -> PathBuf {
        self.state_dir.join("last.txt")
    }

    pub fn worker_log(&self) -> PathBuf {
        self.state_dir.join("worker.log")
    }

    pub fn default_partial_file(&self) -> PathBuf {
        self.state_dir.join("partial.txt")
    }
}

/// Load config from `paths.config_file`, creating the default file if missing.
pub fn load_or_create(paths: &Paths) -> Result<Config, String> {
    load_or_create_at(&paths.config_file)
}

pub fn load_or_create_at(config_file: &Path) -> Result<Config, String> {
    if !config_file.exists() {
        let cfg = Config::default();
        write_default(config_file, &cfg)?;
        return Ok(cfg);
    }
    let text = fs::read_to_string(config_file)
        .map_err(|e| format!("cannot read config {}: {e}", config_file.display()))?;
    Config::from_json_str(&text).map_err(|e| format!("{}: {e}", config_file.display()))
}

pub fn write_default(config_file: &Path, cfg: &Config) -> Result<(), String> {
    if let Some(parent) = config_file.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let body = cfg.to_json().to_json_pretty();
    fs::write(config_file, body)
        .map_err(|e| format!("cannot write config {}: {e}", config_file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrip() {
        let cfg = Config::default();
        assert_eq!(cfg.lang, "es");
        assert_eq!(cfg.source, SourceMode::Auto);
        assert_eq!(cfg.paste, PasteMode::Type);
        assert_eq!(cfg.max_seconds, 120);
        assert_eq!(cfg.model, "en-es-it-pt");
        assert!(cfg.notify);
        assert!(!cfg.live);
        let text = cfg.to_json().to_json_pretty();
        let parsed = Config::from_json_str(&text).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn partial_config_uses_defaults_and_overrides() {
        let cfg = Config::from_json_str(
            r#"{"lang":"auto","source":"bluetooth","paste":"ctrl-v","max_seconds":30,"beam":2,"models_dir":"/opt/m","partial_file":"/tmp/p.txt","notify":false,"live":true}"#,
        )
        .unwrap();
        assert_eq!(cfg.lang, "auto");
        assert_eq!(cfg.source, SourceMode::Bluetooth);
        assert_eq!(cfg.paste, PasteMode::CtrlV);
        assert_eq!(cfg.max_seconds, 30);
        assert_eq!(cfg.beam, Some(2));
        assert_eq!(cfg.models_dir.as_deref(), Some(Path::new("/opt/m")));
        assert_eq!(cfg.partial_file.as_deref(), Some(Path::new("/tmp/p.txt")));
        assert_eq!(cfg.model, "en-es-it-pt");
        assert!(!cfg.notify);
        assert!(cfg.live);

        let cfg = Config::from_json_str("{}").unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn invalid_config_errors() {
        assert!(Config::from_json_str("[]").is_err());
        assert!(Config::from_json_str(r#"{"source":"bogus"}"#).is_err());
        assert!(Config::from_json_str(r#"{"paste":"paste"}"#).is_err());
        assert!(Config::from_json_str(r#"{"max_seconds":0}"#).is_err());
        assert!(Config::from_json_str(r#"{"max_seconds":"5"}"#).is_err());
        assert!(Config::from_json_str(r#"{"lang":""}"#).is_err());
        assert!(Config::from_json_str(r#"{"beam":0}"#).is_err());
        assert!(Config::from_json_str(r#"{"notify":"yes"}"#).is_err());
        assert!(Config::from_json_str(r#"{"notify":1}"#).is_err());
        assert!(Config::from_json_str(r#"{"live":"yes"}"#).is_err());
        assert!(Config::from_json_str(r#"{"live":1}"#).is_err());
        assert!(Config::from_json_str("{not json").is_err());
    }
}
