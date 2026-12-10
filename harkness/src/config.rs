use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::Deserialize;

/// `~/.config/agent-harkness/config.toml`. Every field is optional.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// GitHub hosts to watch; each must be logged in with `gh auth login`.
    pub hosts: Vec<String>,
    pub poll_seconds: u64,
    /// Titles longer than this are cut in the list; expand a row or press `w` to see them.
    pub title_max: usize,
    pub snooze_hours: i64,
    /// Comment authors whose activity never makes a task "new" again (bots are always ignored).
    pub ignore_authors: Vec<String>,
    pub limits: Limits,
    pub engine: Engine,
    /// Existing clones to review in, by `owner/repo`. Others are cloned under the data folder.
    pub clones: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Passed to `claude --max-budget-usd`. Reviews measured $0.85 (40 lines) to $2.20 (2,000
    /// lines); a run that hits the cap is paid for and returns nothing, so keep headroom.
    pub max_cost_per_run_usd: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_cost_per_run_usd: 10.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Engine {
    /// The Claude Code binary.
    pub command: String,
    pub model: String,
    /// Off: jobs run on Claude Code's own login and `ANTHROPIC_API_KEY` is removed from their
    /// environment, so a key exported for other tools never gets billed by accident.
    pub use_api_key: bool,
    pub timeout_minutes: u64,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            command: "claude".into(),
            model: "claude-opus-5-5".into(),
            use_api_key: false,
            timeout_minutes: 30,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hosts: vec!["github.com".into()],
            poll_seconds: 60,
            title_max: 48,
            snooze_hours: 4,
            ignore_authors: vec![],
            limits: Limits::default(),
            engine: Engine::default(),
            clones: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_dir().join("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn ignores(&self, login: &str) -> bool {
        login.ends_with("[bot]") || self.ignore_authors.iter().any(|a| a == login)
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// XDG paths on every OS, so the locations in the README hold on macOS too.
pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("agent-harkness")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
        .join("agent-harkness")
}

pub fn db_path() -> PathBuf {
    data_dir().join("harkness.db")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        let c: Config = toml::from_str("").unwrap();
        assert_eq!(c.title_max, 48);
        assert_eq!(c.hosts, ["github.com"]);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<Config>("titel_max = 3").is_err());
    }

    #[test]
    fn bots_are_ignored() {
        let c = Config {
            ignore_authors: vec!["ci-helper".into()],
            ..Config::default()
        };
        assert!(c.ignores("dependabot[bot]"));
        assert!(c.ignores("ci-helper"));
        assert!(!c.ignores("alice"));
    }
}
