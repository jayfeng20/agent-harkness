use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::tui::theme::Theme;

/// `~/.config/prq/config.toml`. Every field is optional.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// GitHub hosts to watch; each must be logged in with `gh auth login`.
    pub hosts: Vec<String>,
    pub poll_seconds: u64,
    /// Titles longer than this are cut in the list; expand a row or press `w` to see them.
    pub title_max: usize,
    /// The TUI's colours; `prq --theme` overrides it.
    pub theme: Theme,
    pub snooze_hours: i64,
    /// Comment authors whose activity never makes a task "new" again (bots are always ignored).
    pub ignore_authors: Vec<String>,
    /// Show a desktop notification when a draft is ready.
    pub notify: bool,
    pub auto_run: AutoRun,
    pub limits: Limits,
    /// PRs never drafted automatically; `a` still drafts them.
    pub skip: Vec<Skip>,
    pub engine: Engine,
    /// Existing clones to review in, by `owner/repo`. Others are cloned under the data folder.
    pub clones: BTreeMap<String, String>,
}

/// Which events start a draft without you asking. Only requests that arrive after prq first
/// watched count, so the first start doesn't draft every old request at once.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoRun {
    pub review_requested: bool,
    /// Your review was requested again after you reviewed.
    pub re_review_requested: bool,
    pub team_review_requested: bool,
    /// Draft replies when others comment on your PR.
    pub comments_on_my_pr: bool,
    /// Draft replies to your comments, and to mentions of you, on others' PRs.
    pub replies_to_me: bool,
    /// The author pushed after a draft you haven't sent yet.
    pub redraft_stale: bool,
}

impl Default for AutoRun {
    fn default() -> Self {
        Self {
            review_requested: true,
            re_review_requested: true,
            team_review_requested: false,
            comments_on_my_pr: true,
            replies_to_me: true,
            redraft_stale: true,
        }
    }
}

/// Matches PRs by repo (`owner/repo`), by author, or both.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Skip {
    pub repo: Option<String>,
    pub author: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Passed to `claude --max-budget-usd`. Reviews measured $0.85 (40 lines) to $2.20 (2,000
    /// lines); a run that hits the cap is paid for and returns nothing, so keep headroom.
    pub max_cost_per_run_usd: f64,
    /// Automatic runs stop for the day (local time) once finished runs have cost this much.
    pub max_cost_per_day_usd: f64,
    pub max_parallel_jobs: usize,
    /// Wait until a PR has been quiet this long, so a burst of pushes or comments gets one draft.
    pub wait_for_quiet_minutes: i64,
    /// Larger PRs (additions + deletions) are only drafted when you press `a`.
    pub max_changed_lines: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_cost_per_run_usd: 10.0,
            max_cost_per_day_usd: 20.0,
            max_parallel_jobs: 2,
            wait_for_quiet_minutes: 5,
            max_changed_lines: 1500,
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
            theme: Theme::Default,
            snooze_hours: 4,
            ignore_authors: vec![],
            notify: true,
            auto_run: AutoRun::default(),
            limits: Limits::default(),
            skip: vec![],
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
        .join("prq")
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/share"))
        .join("prq")
}

pub fn db_path() -> PathBuf {
    data_dir().join("prq.db")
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
    fn readme_example_parses() {
        let readme = include_str!("../README.md");
        let start = readme.find("```toml\nhosts").expect("README config example") + "```toml\n".len();
        let example = &readme[start..start + readme[start..].find("```").unwrap()];
        let c: Config = toml::from_str(example).unwrap();
        assert_eq!(c.skip[0].repo.as_deref(), Some("org/huge-monorepo"));
        assert_eq!(c.clones["org/repo"], "~/code/repo");
        let c: Config = toml::from_str(r#"theme = "catppuccin-frappe""#).unwrap();
        assert_eq!(c.theme, Theme::CatppuccinFrappe, "same names as --theme");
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
