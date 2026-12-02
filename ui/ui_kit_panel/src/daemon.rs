//! Native background daemon management for `blitzkrieg`:
//! `start`, `stop`, `restart`, `status`, and `logs`.
//!
//! Spawns `blitzkrieg run` detached from the controlling terminal via `setsid()`
//! on Unix, records `{ pid, pgid, mode, socket, started_at_ms }` in
//! `data/blitzkrieg.pid`, and writes stdout/stderr to `data/logs/blitzkrieg.log`
//! with simple size-based rotation.

use crate::stop_stack;
use blitzkrieg_ui_kit::socket_served;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PID_FILE_REL: &str = "data/blitzkrieg.pid";
pub const LOG_FILE_REL: &str = "data/logs/blitzkrieg.log";
pub const DEFAULT_STOP_GRACE_SECS: u64 = 15;
const LOG_ROTATE_MAX_BYTES: u64 = 10 * 1024 * 1024;
const LOG_ROTATE_KEEP: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PidRecord {
    pub pid: u32,
    pub pgid: u32,
    pub mode: String,
    pub socket: String,
    pub started_at_ms: u64,
}

impl PidRecord {
    pub fn to_json_string(&self) -> String {
        json!({
            "pid": self.pid,
            "pgid": self.pgid,
            "mode": self.mode,
            "socket": self.socket,
            "started_at_ms": self.started_at_ms,
        })
        .to_string()
    }

    pub fn from_json_str(raw: &str) -> io::Result<Self> {
        let v: Value =
            serde_json::from_str(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let pid = v
            .get("pid")
            .and_then(Value::as_u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing pid"))?
            as u32;
        let pgid = v.get("pgid").and_then(Value::as_u64).unwrap_or(pid as u64) as u32;
        let mode = v
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("dry")
            .to_string();
        let socket = v
            .get("socket")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let started_at_ms = v.get("started_at_ms").and_then(Value::as_u64).unwrap_or(0);
        Ok(Self {
            pid,
            pgid,
            mode,
            socket,
            started_at_ms,
        })
    }
}

#[derive(Debug, Clone)]
pub struct StartOptions {
    pub mode: Option<String>,
    pub replace: bool,
    pub socket: String,
    pub passthrough_args: Vec<String>,
}

/// Resolve the effective mode label for PID/status display when `--mode` is omitted.
pub fn effective_mode_from_env(explicit: Option<&str>) -> String {
    if let Some(m) = explicit {
        return m.to_string();
    }
    match std::env::var("DRY_RUN") {
        Ok(v) if v.trim().eq_ignore_ascii_case("false") || v.trim() == "0" => "live".to_string(),
        _ => "dry".to_string(),
    }
}

pub fn pid_file_path(cwd: &Path) -> PathBuf {
    cwd.join(PID_FILE_REL)
}

pub fn log_file_path(cwd: &Path) -> PathBuf {
    cwd.join(LOG_FILE_REL)
}

pub fn read_pid_record(path: &Path) -> Option<PidRecord> {
    let raw = fs::read_to_string(path).ok()?;
    PidRecord::from_json_str(&raw).ok()
}

pub fn write_pid_record(path: &Path, rec: &PidRecord) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{}\n", rec.to_json_string()))
}

#[cfg(unix)]
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: kill(pid, 0) only probes process existence without sending a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    matches!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM))
}

#[cfg(not(unix))]
pub fn is_pid_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn signal_process_group(pgid: u32, sig: libc::c_int) -> bool {
    if pgid == 0 {
        return false;
    }
    // SAFETY: negative pid targets the entire process group created by setsid().
    unsafe { libc::kill(-(pgid as libc::pid_t), sig) == 0 }
}

#[cfg(unix)]
fn is_pgid_alive(pgid: u32) -> bool {
    if pgid == 0 {
        return false;
    }
    // SAFETY: signal 0 probes whether any process remains in the group.
    let rc = unsafe { libc::kill(-(pgid as libc::pid_t), 0) };
    if rc == 0 {
        return true;
    }
    matches!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM))
}

/// Rotate `path` to `.1`..`.N` when its current size reaches `max_bytes`.
pub fn rotate_log_if_needed(path: &Path, max_bytes: u64, keep: usize) -> io::Result<()> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.len() < max_bytes || keep == 0 {
        return Ok(());
    }
    for idx in (1..=keep).rev() {
        let dst = PathBuf::from(format!("{}.{}", path.display(), idx));
        if idx == keep && dst.exists() {
            let _ = fs::remove_file(&dst);
        }
        if idx > 1 {
            let src = PathBuf::from(format!("{}.{}", path.display(), idx - 1));
            if src.exists() {
                fs::rename(src, dst)?;
            }
        } else {
            fs::rename(path, dst)?;
        }
    }
    Ok(())
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn format_uptime(started_at_ms: u64, now_ms: u64) -> String {
    if started_at_ms == 0 || now_ms < started_at_ms {
        return "unknown".to_string();
    }
    let secs = (now_ms - started_at_ms) / 1000;
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem = secs % 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m {rem}s")
    } else if hours > 0 {
        format!("{hours}h {mins}m {rem}s")
    } else if mins > 0 {
        format!("{mins}m {rem}s")
    } else {
        format!("{rem}s")
    }
}

/// Start `blitzkrieg run` in a detached background session.
pub fn start(opts: &StartOptions) -> io::Result<PidRecord> {
    let cwd = std::env::current_dir()?;
    let pid_path = pid_file_path(&cwd);
    let log_path = log_file_path(&cwd);

    let existing_pid = read_pid_record(&pid_path).filter(|r| is_pid_alive(r.pid));
    let existing_sock = socket_served(&opts.socket);

    if existing_pid.is_some() || existing_sock {
        if !opts.replace {
            let detail = match existing_pid {
                Some(r) => format!(
                    "daemon already running (PID {}, PGID {}, mode={}, socket={})",
                    r.pid, r.pgid, r.mode, r.socket
                ),
                None => format!("an existing core is already serving socket {}", opts.socket),
            };
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{detail}. Run `blitzkrieg stop` first or pass `--replace` to cleanly replace it."
                ),
            ));
        }
        stop(&opts.socket, Duration::from_secs(DEFAULT_STOP_GRACE_SECS))?;
        if socket_served(&opts.socket) {
            return Err(io::Error::other(format!(
                "existing core on {} did not release the socket after stop",
                opts.socket
            )));
        }
    } else if pid_path.exists() {
        let _ = fs::remove_file(&pid_path);
    }

    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)?;
    }
    rotate_log_if_needed(&log_path, LOG_ROTATE_MAX_BYTES, LOG_ROTATE_KEEP)?;

    let log_out = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)?;
    let log_err = log_out.try_clone()?;

    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(&exe);
    cmd.arg("run");
    if let Some(ref mode) = opts.mode {
        cmd.arg("--mode").arg(mode);
    }
    cmd.arg("--socket").arg(&opts.socket);
    for extra in &opts.passthrough_args {
        cmd.arg(extra);
    }
    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid() is async-signal-safe and detaches the daemon into its
        // own session and process group (PGID == child PID).
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let effective_mode = effective_mode_from_env(opts.mode.as_deref());
    let rec = PidRecord {
        pid,
        pgid: pid,
        mode: effective_mode,
        socket: opts.socket.clone(),
        started_at_ms: now_epoch_ms(),
    };
    write_pid_record(&pid_path, &rec)?;

    // Wait briefly so an immediate startup failure (e.g., missing credentials or
    // invalid flag) surfaces to the caller instead of failing silently.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            let _ = fs::remove_file(&pid_path);
            return Err(io::Error::other(format!(
                "daemon exited immediately with status {status}; check {}",
                log_path.display()
            )));
        }
        if socket_served(&opts.socket) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    println!(
        "blitzkrieg: started in background (PID {}, PGID {}, mode={})",
        rec.pid, rec.pgid, rec.mode
    );
    println!("  socket : {}", rec.socket);
    println!("  log    : {}", log_path.display());
    println!("  pidfile: {}", pid_path.display());
    Ok(rec)
}

/// Stop the background process group (from `data/blitzkrieg.pid`) and any
/// remaining core/gateway attached to `socket`.
pub fn stop(socket: &str, grace: Duration) -> io::Result<()> {
    let cwd = std::env::current_dir()?;
    let pid_path = pid_file_path(&cwd);

    if let Some(rec) = read_pid_record(&pid_path) {
        #[cfg(unix)]
        if is_pgid_alive(rec.pgid) || is_pid_alive(rec.pid) {
            let _ = signal_process_group(rec.pgid, libc::SIGTERM);
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                if !is_pgid_alive(rec.pgid) && !is_pid_alive(rec.pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if is_pgid_alive(rec.pgid) || is_pid_alive(rec.pid) {
                let _ = signal_process_group(rec.pgid, libc::SIGKILL);
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        let _ = fs::remove_file(&pid_path);
    }

    // Also sweep any orphaned core/gateway bound to the socket (Supervisor puts
    // blitzkrieg-core in its own process group, or a prior session may have left
    // an adopted core behind).
    let code = stop_stack::run(socket, grace);
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "stop_stack exited with status {code}"
        )))
    }
}

/// Restart the background daemon; when `mode` is None, respects `.env` `DRY_RUN`.
pub fn restart(
    mode: Option<String>,
    socket: String,
    passthrough_args: Vec<String>,
) -> io::Result<PidRecord> {
    stop(&socket, Duration::from_secs(DEFAULT_STOP_GRACE_SECS))?;
    start(&StartOptions {
        mode,
        replace: true,
        socket,
        passthrough_args,
    })
}

/// Print daemon & IPC status. Returns `Ok(true)` if running, `Ok(false)` if stopped.
pub fn status(socket: &str) -> io::Result<bool> {
    let cwd = std::env::current_dir()?;
    let pid_path = pid_file_path(&cwd);
    let rec = read_pid_record(&pid_path);
    let now_ms = now_epoch_ms();

    let (daemon_alive, effective_socket) = match &rec {
        Some(r) => {
            let sock = if !r.socket.is_empty() {
                r.socket.as_str()
            } else {
                socket
            };
            (is_pid_alive(r.pid), sock)
        }
        None => (false, socket),
    };
    let ipc_up = socket_served(effective_socket);

    match (&rec, daemon_alive) {
        (Some(r), true) => {
            println!("status : running");
            println!("pid    : {} (pgid {})", r.pid, r.pgid);
            println!("mode   : {}", r.mode);
            println!("uptime : {}", format_uptime(r.started_at_ms, now_ms));
            println!("socket : {}", effective_socket);
            println!(
                "ipc    : {}",
                if ipc_up { "connected" } else { "unreachable" }
            );
            Ok(true)
        }
        (Some(r), false) if ipc_up => {
            println!(
                "status : degraded (daemon PID {} not running, but IPC socket is active)",
                r.pid
            );
            println!("socket : {}", effective_socket);
            println!("ipc    : connected (unmanaged / adopted core)");
            println!("hint   : run `blitzkrieg start --replace` or `blitzkrieg stop` to clean up");
            Ok(true)
        }
        (_, false) if ipc_up => {
            println!("status : running (unmanaged — no pidfile)");
            println!("socket : {}", effective_socket);
            println!("ipc    : connected");
            Ok(true)
        }
        (Some(r), false) => {
            println!("status : stopped (stale pidfile for PID {})", r.pid);
            println!("socket : {}", effective_socket);
            println!("ipc    : disconnected");
            Ok(false)
        }
        (None, _) => {
            println!("status : stopped");
            println!("socket : {}", effective_socket);
            println!("ipc    : disconnected");
            Ok(false)
        }
    }
}

/// Return the trailing `max_lines` lines from `content`.
pub fn tail_lines(content: &str, max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    let all: Vec<&str> = content.lines().collect();
    let start = all.len().saturating_sub(max_lines);
    let mut out = all[start..].join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Print the last `lines` of `data/logs/blitzkrieg.log`, optionally following new output.
pub fn logs(follow: bool, lines: usize) -> io::Result<()> {
    let cwd = std::env::current_dir()?;
    let log_path = log_file_path(&cwd);
    if !log_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("log file not found: {}", log_path.display()),
        ));
    }

    let mut file = File::open(&log_path)?;
    let mut buf = String::new();
    file.read_to_string(&mut buf)?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(tail_lines(&buf, lines).as_bytes())?;
    stdout.flush()?;

    if !follow {
        return Ok(());
    }

    let mut pos = file.metadata()?.len();
    drop(stdout);
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let meta = match fs::metadata(&log_path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.len() < pos {
            // File was rotated or truncated; reopen from start.
            file = File::open(&log_path)?;
            pos = 0;
        }
        if meta.len() > pos {
            file.seek(SeekFrom::Start(pos))?;
            let mut chunk = Vec::new();
            let n = file.read_to_end(&mut chunk)?;
            if n > 0 {
                let mut out = io::stdout().lock();
                out.write_all(&chunk)?;
                out.flush()?;
                pos += n as u64;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_record_roundtrip_preserves_fields() {
        let rec = PidRecord {
            pid: 4242,
            pgid: 4242,
            mode: "dry".into(),
            socket: "/tmp/blitzkrieg-core-test.sock".into(),
            started_at_ms: 1_796_128_000_000,
        };
        let encoded = rec.to_json_string();
        let decoded = PidRecord::from_json_str(&encoded).expect("decode pid record");
        assert_eq!(decoded, rec);
    }

    #[test]
    fn tail_lines_returns_exact_suffix() {
        let sample = "line1\nline2\nline3\nline4\n";
        assert_eq!(tail_lines(sample, 2), "line3\nline4\n");
        assert_eq!(tail_lines(sample, 10), "line1\nline2\nline3\nline4\n");
        assert_eq!(tail_lines(sample, 0), "");
    }

    #[test]
    fn format_uptime_human_readable() {
        assert_eq!(format_uptime(1000, 1000 + 45_000), "45s");
        assert_eq!(format_uptime(1000, 1000 + 125_000), "2m 5s");
        assert_eq!(format_uptime(1000, 1000 + 3_661_000), "1h 1m 1s");
        assert_eq!(format_uptime(1000, 1000 + 90_061_000), "1d 1h 1m 1s");
        assert_eq!(format_uptime(0, 5000), "unknown");
    }

    #[test]
    fn rotate_log_shifts_generations_when_over_limit() {
        let dir = std::env::temp_dir().join(format!("bk-daemon-rotate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("blitzkrieg.log");

        fs::write(&log, "0123456789").unwrap();
        rotate_log_if_needed(&log, 5, 2).unwrap();
        assert!(!log.exists());
        assert_eq!(
            fs::read_to_string(dir.join("blitzkrieg.log.1")).unwrap(),
            "0123456789"
        );

        fs::write(&log, "abcdefghij").unwrap();
        rotate_log_if_needed(&log, 5, 2).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("blitzkrieg.log.1")).unwrap(),
            "abcdefghij"
        );
        assert_eq!(
            fs::read_to_string(dir.join("blitzkrieg.log.2")).unwrap(),
            "0123456789"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
