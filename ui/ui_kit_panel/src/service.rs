//! System service management for `blitzkrieg service`:
//! `install`, `uninstall`, `status`, and `restart`.
//!
//! - Linux: systemd (`/etc/systemd/system/blitzkrieg.service` for root,
//!   `~/.config/systemd/user/blitzkrieg.service` for non-root).
//! - macOS: launchd (`~/Library/LaunchAgents/com.blitzkrieg.bot.plist`).

use crate::daemon::{self, DEFAULT_STOP_GRACE_SECS};
use blitzkrieg_ui_kit::socket_served;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const SYSTEMD_SERVICE_NAME: &str = "blitzkrieg.service";
pub const LAUNCHD_LABEL: &str = "com.blitzkrieg.bot";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceAction {
    Install { mode: Option<String>, replace: bool },
    Uninstall,
    Status,
    Restart,
}

#[derive(Debug, Clone)]
pub struct ServiceSpec {
    pub exe: PathBuf,
    pub cwd: PathBuf,
    pub mode: Option<String>,
    pub home: String,
    pub path_env: String,
    pub user: Option<String>,
}

/// Render a hardened systemd unit file for 7x24 VPS hosting.
pub fn render_systemd_unit(spec: &ServiceSpec, system_scope: bool) -> String {
    let mut unit = String::new();
    unit.push_str("[Unit]\n");
    unit.push_str("Description=Blitzkrieg TradingOS\n");
    unit.push_str("After=network-online.target\n");
    unit.push_str("Wants=network-online.target\n\n");
    unit.push_str("[Service]\n");
    unit.push_str("Type=simple\n");
    if system_scope {
        if let Some(ref user) = spec.user {
            unit.push_str(&format!("User={user}\n"));
        }
    }
    unit.push_str(&format!("WorkingDirectory={}\n", spec.cwd.display()));
    unit.push_str(&format!("Environment=HOME={}\n", spec.home));
    unit.push_str(&format!("Environment=PATH={}\n", spec.path_env));
    match &spec.mode {
        Some(mode) => unit.push_str(&format!(
            "ExecStart={} run --mode {mode}\n",
            spec.exe.display()
        )),
        None => unit.push_str(&format!("ExecStart={} run\n", spec.exe.display())),
    }
    unit.push_str("Restart=on-failure\n");
    unit.push_str("RestartSec=3\n");
    unit.push_str("KillMode=control-group\n");
    unit.push_str("TimeoutStopSec=15\n");
    unit.push_str("LimitNOFILE=65535\n");
    unit.push_str("StandardOutput=journal\n");
    unit.push_str("StandardError=journal\n\n");
    unit.push_str("[Install]\n");
    if system_scope {
        unit.push_str("WantedBy=multi-user.target\n");
    } else {
        unit.push_str("WantedBy=default.target\n");
    }
    unit
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Render a macOS LaunchAgent plist for `com.blitzkrieg.bot`.
pub fn render_launchd_plist(spec: &ServiceSpec) -> String {
    let log_path = daemon::log_file_path(&spec.cwd);
    let exe = xml_escape(&spec.exe.display().to_string());
    let cwd = xml_escape(&spec.cwd.display().to_string());
    let mode_args = match &spec.mode {
        Some(m) => format!(
            "\n    <string>--mode</string>\n    <string>{}</string>",
            xml_escape(m)
        ),
        None => String::new(),
    };
    let home = xml_escape(&spec.home);
    let path_env = xml_escape(&spec.path_env);
    let log = xml_escape(&log_path.display().to_string());

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>WorkingDirectory</key>
  <string>{cwd}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>run</string>{mode_args}
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>HOME</key>
    <string>{home}</string>
    <key>PATH</key>
    <string>{path_env}</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#
    )
}

fn build_spec(mode: Option<String>) -> io::Result<ServiceSpec> {
    let exe = std::env::current_exe()?;
    let cwd = std::env::current_dir()?;
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
    let path_env = std::env::var("PATH").unwrap_or_else(|_| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string()
    });
    let user = std::env::var("USER").ok();
    Ok(ServiceSpec {
        exe,
        cwd,
        mode,
        home,
        path_env,
        user,
    })
}

fn run_checked(cmd: &mut Command, label: &str) -> io::Result<()> {
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{label} exited with {status}")))
    }
}

pub fn execute(action: ServiceAction, socket: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        execute_linux(action, socket)
    }
    #[cfg(target_os = "macos")]
    {
        execute_macos(action, socket)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (action, socket);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "blitzkrieg service is supported on Linux (systemd) and macOS (launchd)",
        ))
    }
}

#[cfg(target_os = "linux")]
fn is_root() -> bool {
    // SAFETY: geteuid() has no preconditions and never fails.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(target_os = "linux")]
fn systemd_unit_path(system_scope: bool, home: &str) -> PathBuf {
    if system_scope {
        PathBuf::from("/etc/systemd/system").join(SYSTEMD_SERVICE_NAME)
    } else {
        Path::new(home)
            .join(".config/systemd/user")
            .join(SYSTEMD_SERVICE_NAME)
    }
}

#[cfg(target_os = "linux")]
fn systemctl_cmd(system_scope: bool) -> Command {
    let mut cmd = Command::new("systemctl");
    if !system_scope {
        cmd.arg("--user");
    }
    cmd
}

#[cfg(target_os = "linux")]
fn execute_linux(action: ServiceAction, socket: &str) -> io::Result<()> {
    let system_scope = is_root();
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
    let unit_path = systemd_unit_path(system_scope, &home);

    match action {
        ServiceAction::Install { mode, replace } => {
            if socket_served(socket) {
                if replace {
                    daemon::stop(socket, Duration::from_secs(DEFAULT_STOP_GRACE_SECS))?;
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "an existing core is already serving {socket}; pass `--replace` to stop it before installing the service"
                        ),
                    ));
                }
            }
            let spec = build_spec(mode)?;
            if let Some(parent) = unit_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let content = render_systemd_unit(&spec, system_scope);
            fs::write(&unit_path, content)?;
            run_checked(
                systemctl_cmd(system_scope).arg("daemon-reload"),
                "systemctl daemon-reload",
            )?;
            run_checked(
                systemctl_cmd(system_scope).args(["enable", "--now", SYSTEMD_SERVICE_NAME]),
                "systemctl enable --now",
            )?;
            println!("blitzkrieg: systemd service installed and started");
            println!("  unit: {}", unit_path.display());
            Ok(())
        }
        ServiceAction::Uninstall => {
            let _ = systemctl_cmd(system_scope)
                .args(["disable", "--now", SYSTEMD_SERVICE_NAME])
                .status();
            if unit_path.exists() {
                fs::remove_file(&unit_path)?;
            }
            run_checked(
                systemctl_cmd(system_scope).arg("daemon-reload"),
                "systemctl daemon-reload",
            )?;
            println!(
                "blitzkrieg: systemd service removed ({})",
                unit_path.display()
            );
            Ok(())
        }
        ServiceAction::Status => {
            let status = systemctl_cmd(system_scope)
                .args(["status", SYSTEMD_SERVICE_NAME, "--no-pager"])
                .status()?;
            if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "systemctl status exited with {status}"
                )))
            }
        }
        ServiceAction::Restart => {
            run_checked(
                systemctl_cmd(system_scope).args(["restart", SYSTEMD_SERVICE_NAME]),
                "systemctl restart",
            )?;
            println!("blitzkrieg: systemd service restarted");
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
fn launchd_plist_path(home: &str) -> PathBuf {
    Path::new(home)
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"))
}

#[cfg(target_os = "macos")]
fn launchd_domain() -> String {
    // SAFETY: getuid() has no preconditions and never fails.
    let uid = unsafe { libc::getuid() };
    format!("gui/{uid}")
}

#[cfg(target_os = "macos")]
fn execute_macos(action: ServiceAction, socket: &str) -> io::Result<()> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let plist_path = launchd_plist_path(&home);
    let domain = launchd_domain();
    let target = format!("{domain}/{LAUNCHD_LABEL}");

    match action {
        ServiceAction::Install { mode, replace } => {
            if socket_served(socket) {
                if replace {
                    daemon::stop(socket, Duration::from_secs(DEFAULT_STOP_GRACE_SECS))?;
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "an existing core is already serving {socket}; pass `--replace` to stop it before installing the service"
                        ),
                    ));
                }
            }
            let spec = build_spec(mode)?;
            if let Some(parent) = plist_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if let Some(log_dir) = daemon::log_file_path(&spec.cwd).parent() {
                fs::create_dir_all(log_dir)?;
            }
            fs::write(&plist_path, render_launchd_plist(&spec))?;
            let _ = Command::new("launchctl")
                .args(["bootout", &target])
                .status();
            run_checked(
                Command::new("launchctl").args([
                    "bootstrap",
                    &domain,
                    &plist_path.display().to_string(),
                ]),
                "launchctl bootstrap",
            )?;
            println!("blitzkrieg: launchd agent installed and started");
            println!("  plist: {}", plist_path.display());
            Ok(())
        }
        ServiceAction::Uninstall => {
            let _ = Command::new("launchctl")
                .args(["bootout", &target])
                .status();
            if plist_path.exists() {
                fs::remove_file(&plist_path)?;
            }
            println!(
                "blitzkrieg: launchd agent removed ({})",
                plist_path.display()
            );
            Ok(())
        }
        ServiceAction::Status => run_checked(
            Command::new("launchctl").args(["print", &target]),
            "launchctl print",
        ),
        ServiceAction::Restart => {
            run_checked(
                Command::new("launchctl").args(["kickstart", "-k", &target]),
                "launchctl kickstart",
            )?;
            println!("blitzkrieg: launchd agent restarted");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_spec(mode: Option<&str>) -> ServiceSpec {
        ServiceSpec {
            exe: PathBuf::from("/root/BlitzkriegBot/target/release/blitzkrieg"),
            cwd: PathBuf::from("/root/BlitzkriegBot"),
            mode: mode.map(str::to_string),
            home: "/root".into(),
            path_env: "/usr/local/bin:/usr/bin:/bin".into(),
            user: Some("root".into()),
        }
    }

    #[test]
    fn systemd_unit_contains_hardened_directives_and_respects_env_when_mode_omitted() {
        let unit = render_systemd_unit(&sample_spec(None), true);
        assert!(unit.contains("After=network-online.target"));
        assert!(unit.contains("Wants=network-online.target"));
        assert!(unit.contains("User=root"));
        assert!(unit.contains("WorkingDirectory=/root/BlitzkriegBot"));
        assert!(unit.contains("ExecStart=/root/BlitzkriegBot/target/release/blitzkrieg run\n"));
        assert!(!unit.contains("--mode"));
        assert!(unit.contains("KillMode=control-group"));
        assert!(unit.contains("TimeoutStopSec=15"));
        assert!(unit.contains("LimitNOFILE=65535"));
        assert!(unit.contains("WantedBy=multi-user.target"));
    }

    #[test]
    fn systemd_unit_includes_mode_when_explicitly_set() {
        let unit = render_systemd_unit(&sample_spec(Some("live")), false);
        assert!(!unit.contains("User=root"));
        assert!(unit
            .contains("ExecStart=/root/BlitzkriegBot/target/release/blitzkrieg run --mode live\n"));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn launchd_plist_contains_required_keys() {
        let plist = render_launchd_plist(&sample_spec(None));
        assert!(plist.contains("<string>com.blitzkrieg.bot</string>"));
        assert!(plist.contains("<string>/root/BlitzkriegBot/target/release/blitzkrieg</string>"));
        assert!(!plist.contains("--mode"));
        assert!(plist.contains("<key>KeepAlive</key>"));
        assert!(plist.contains("data/logs/blitzkrieg.log"));

        let explicit = render_launchd_plist(&sample_spec(Some("live")));
        assert!(explicit.contains("<string>--mode</string>"));
        assert!(explicit.contains("<string>live</string>"));
    }
}
