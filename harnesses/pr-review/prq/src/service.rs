//! Runs the service (`prq daemon`) in the background with launchd (macOS), so drafts are ready
//! when you sit down. It starts at login and restarts if it crashes, but not after `prq stop`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config;

const LABEL: &str = "prq.daemon";

fn plist_path() -> PathBuf {
    config::home()
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

pub fn log_path() -> PathBuf {
    config::data_dir().join("daemon.log")
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// launchd starts agents with a bare PATH and none of your shell's variables, so the ones prq
/// needs (to find `gh`, `git` and `claude`, and its own folders) are copied in at install time.
pub fn plist(exe: &Path, env: &[(String, String)], log: &Path) -> String {
    let env: String = env
        .iter()
        .map(|(k, v)| format!("\t\t<key>{}</key>\n\t\t<string>{}</string>\n", xml(k), xml(v)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
		<string>daemon</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
{env}	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>StandardOutPath</key>
	<string>{}</string>
	<key>StandardErrorPath</key>
	<string>{}</string>
</dict>
</plist>
"#,
        xml(&exe.to_string_lossy()),
        xml(&log.to_string_lossy()),
        xml(&log.to_string_lossy()),
    )
}

fn domain() -> Result<String> {
    let out = Command::new("id").arg("-u").output().context("running id -u")?;
    Ok(format!("gui/{}", String::from_utf8_lossy(&out.stdout).trim()))
}

fn launchctl(args: &[&str]) -> Result<std::process::Output> {
    Command::new("launchctl")
        .args(args)
        .output()
        .context("running launchctl")
}

fn macos_only() -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!(
            "the background service uses launchd, so it's macOS only; run `prq daemon` under your own supervisor instead"
        );
    }
    Ok(())
}

/// Writes the agent and (re)starts it, so a new binary or environment takes effect.
pub fn install() -> Result<()> {
    macos_only()?;
    let exe = std::env::current_exe()?.canonicalize()?;
    // TMPDIR and XDG_RUNTIME_DIR place the socket (`daemon::socket_path`).
    let env: Vec<(String, String)> = ["PATH", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR", "TMPDIR"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    let path = plist_path();
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::create_dir_all(config::data_dir())?;
    std::fs::write(&path, plist(&exe, &env, &log_path()))?;
    let domain = domain()?;
    // Not loaded yet is fine; anything else shows up when bootstrap fails.
    let _ = launchctl(&["bootout", &format!("{domain}/{LABEL}")]);
    let out = launchctl(&["bootstrap", &domain, &path.to_string_lossy()])?;
    if !out.status.success() {
        bail!("launchctl bootstrap: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

pub fn installed() -> bool {
    plist_path().exists()
}

/// Starts the installed service, whether it stopped (`prq stop`) or was never loaded.
pub fn start() -> Result<()> {
    macos_only()?;
    let domain = domain()?;
    let target = format!("{domain}/{LABEL}");
    let out = if launchctl(&["print", &target])?.status.success() {
        launchctl(&["kickstart", &target])?
    } else {
        launchctl(&["bootstrap", &domain, &plist_path().to_string_lossy()])?
    };
    if !out.status.success() {
        bail!("launchctl: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    macos_only()?;
    let _ = launchctl(&["bootout", &format!("{}/{LABEL}", domain()?)]);
    match std::fs::remove_file(plist_path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn status() -> Result<String> {
    macos_only()?;
    if !plist_path().exists() {
        return Ok("not installed; `prq service install` starts it".into());
    }
    let out = launchctl(&["print", &format!("{}/{LABEL}", domain()?)])?;
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(&format!("{name} = ")).map(|v| v.to_string()))
    };
    Ok(match (out.status.success(), field("state"), field("pid")) {
        (false, _, _) => format!("installed at {} but not loaded", plist_path().display()),
        (true, Some(state), Some(pid)) => format!("{state} (pid {pid}); log: {}", log_path().display()),
        (true, state, _) => format!("{}; log: {}", state.unwrap_or("loaded".into()), log_path().display()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_runs_the_daemon_with_the_environment() {
        let p = plist(
            Path::new("/bin/prq"),
            &[("PATH".into(), "/usr/bin:/opt/a&b".into())],
            Path::new("/data/daemon.log"),
        );
        assert!(p.contains("<string>/bin/prq</string>\n\t\t<string>daemon</string>"));
        assert!(p.contains("<key>PATH</key>\n\t\t<string>/usr/bin:/opt/a&amp;b</string>"));
        assert!(
            p.contains("<key>SuccessfulExit</key>\n\t\t<false/>"),
            "prq stop stays stopped"
        );
        assert_eq!(p.matches("/data/daemon.log").count(), 2);
    }
}
