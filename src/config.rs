use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::engine::Config;

const DEFAULT_SYNC_INTERVAL_SECS: u64 = 300;

/// Merged runtime configuration. Precedence: CLI flag, config file, default.
pub struct Resolved {
    pub engine: Config,
    pub pi_dir: PathBuf,
    pub sync_interval: u64,
}

impl Resolved {
    pub fn engine(&self) -> Config {
        self.engine.clone()
    }
}

/// Fields admitted in the config file. Missing keys fall back to defaults;
/// each key is independent, so a partial file is always valid.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileConfig {
    #[serde(default)]
    pub data_dir: Option<PathBuf>,
    #[serde(default)]
    pub pi_dir: Option<PathBuf>,
    #[serde(default)]
    pub index_dir: Option<PathBuf>,
    #[serde(default)]
    pub sync_interval: Option<u64>,
}

impl FileConfig {
    /// Load the first config file found, searching in precedence order.
    /// A missing file is an empty config, never an error.
    pub fn load() -> Result<FileConfig> {
        let path = Self::find()?;
        let Some(path) = path else {
            return Ok(FileConfig::default());
        };
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("read config {}", path.display()))?;
        serde_json::from_str(&raw).with_context(|| format!("parse config {}", path.display()))
    }

    /// First existing candidate wins: explicit env var, XDG user config,
    /// then system-wide /etc.
    fn find() -> Result<Option<PathBuf>> {
        let candidates = Self::candidate_paths();
        for path in candidates {
            if path.is_file() {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    fn candidate_paths() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(explicit) = std::env::var("OC_ARCHIVE_CONFIG") {
            if !explicit.is_empty() {
                out.push(PathBuf::from(explicit));
            }
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let user_dir = xdg
            .or_else(|| home.as_ref().map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from("/"));
        out.push(user_dir.join("oc-archive").join("config.json"));
        out.push(PathBuf::from("/etc/oc-archive/config.json"));
        out
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/serafina"))
}

/// Fold CLI overrides, config file values, and built-in defaults into one
/// effective configuration. A CLI flag pointing data_dir relocates the
/// index inside that data dir unless index_dir is also given, preserving
/// the pre-config behavior where `--data-dir X` implies `X/index`.
pub fn resolve(
    cli_data_dir: Option<PathBuf>,
    cli_index_dir: Option<PathBuf>,
    cli_pi_dir: Option<PathBuf>,
    cli_sync_interval: Option<u64>,
) -> Result<Resolved> {
    let file = FileConfig::load()?;

    let data_dir = cli_data_dir
        .clone()
        .or_else(|| file.data_dir.clone())
        .unwrap_or_else(|| home_dir().join(".local/share/opencode"));

    let index_dir = cli_index_dir
        .or_else(|| file.index_dir.clone())
        .unwrap_or_else(|| {
            // Historical default: index sits next to the data dir.
            if cli_data_dir.is_some() || file.data_dir.is_some() {
                data_dir.join("index")
            } else {
                home_dir().join(".local/share/opencode-archive")
            }
        });

    let pi_dir = cli_pi_dir
        .or_else(|| file.pi_dir.clone())
        .unwrap_or_else(|| home_dir().join(".pi/agent/sessions"));

    let sync_interval = cli_sync_interval
        .or(file.sync_interval)
        .unwrap_or(DEFAULT_SYNC_INTERVAL_SECS);

    Ok(Resolved {
        engine: Config::from_dirs(data_dir, index_dir),
        pi_dir,
        sync_interval,
    })
}
