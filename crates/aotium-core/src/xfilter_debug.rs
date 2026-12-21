//! A launcher-owned X11 filter proxy, kept alive for one debug launch.
//!
//! The sandbox starts a filter *behind* a sandboxed launch, and its stderr is
//! folded into the launcher's own log: the proxy never gets a log of its own.
//! When the thing being investigated is the filter itself, what is needed is
//! that proxy's operation log in a file, named after the instance and the JVM
//! that was filtered.
//!
//! This module runs the proxy directly. It mints a private display and cookie
//! (the same way [`crate::sandbox`]'s helper does), starts the launcher binary
//! in its `--aotium-xfilter` mode, and appends every line the proxy prints to
//! `<data>/logs/xfilter-<instance>-<pid>-<stamp>.log`. The game is pointed at
//! the private display by [`crate::launch::XfilterDebug`].
//!
//! Nothing here is on the normal launch path: it is a debugging tool, and it
//! deliberately runs outside bubblewrap so a sandbox problem cannot be mistaken
//! for a filter problem.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::error::{Error, Result};
use crate::sandbox;

/// What the game has to be told to reach the debug proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The `DISPLAY` value: the proxy's socket, as an absolute path.
    pub display: String,
    /// The authority file holding the cookie that opens that display.
    pub auth: PathBuf,
}

/// One debug proxy, alive for as long as this value is.
///
/// Dropping it kills the proxy and removes its private directory; the proxy's
/// own parent-death signal is the backstop for a launcher that dies without
/// running destructors.
pub struct Session {
    pub plan: Plan,
    /// The proxy process, for the log line that names it.
    pub proxy_pid: u32,
    /// Where the game's Java pid goes once it exists.
    game_pid: Sender<u32>,
    log: Arc<Mutex<LogSink>>,
    child: Child,
    dir: PathBuf,
}

impl Session {
    /// Tell the log writer which JVM the proxy is filtering.
    ///
    /// The pid is only known after the game has started, while the proxy's
    /// first lines are printed before that: the writer buffers them and opens
    /// the file here, so the name can carry the pid.
    pub fn set_game_pid(&self, pid: u32) {
        let _ = self.game_pid.send(pid);
    }

    /// The log file, once the game pid has been reported and the file exists.
    pub fn log_path(&self) -> Option<PathBuf> {
        self.log.lock().ok().and_then(|sink| sink.path.clone())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What a running debug proxy reports to the front-end.
#[derive(Debug)]
pub enum Event {
    /// One line of proxy output, for the launcher's own log pane.
    Line(String),
    /// The log file was created; the path is what the user opens.
    LogFile(PathBuf),
    /// The proxy is gone (the game exited, or it died on its own).
    Closed,
}

/// Where the proxy's output goes: buffered until the file name is known.
struct LogSink {
    pending: Vec<String>,
    file: Option<std::fs::File>,
    path: Option<PathBuf>,
}

impl LogSink {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            file: None,
            path: None,
        }
    }

    /// Append a line: to the file when it exists, to the buffer before that.
    fn push(&mut self, line: String) {
        match self.file.as_mut() {
            Some(file) => {
                let _ = writeln!(file, "{line}");
                let _ = file.flush();
            }
            None => self.pending.push(line),
        }
    }

    /// Open the log file at `path` and write everything held so far.
    fn attach(&mut self, path: PathBuf, header: &[String]) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        for line in header.iter().chain(self.pending.iter()) {
            writeln!(file, "{line}")?;
        }
        file.flush()?;
        self.pending.clear();
        self.file = Some(file);
        self.path = Some(path);
        Ok(())
    }
}

/// Sanitize `instance` into something a file name may carry on every platform.
///
/// A version directory is a user-visible string and may hold anything the file
/// system accepted; the log name only has to be recognizable, not lossless.
fn sanitized(instance: &str) -> String {
    let mut out: String = instance
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out.push_str("instance");
    }
    // Keep the base name inside every platform's limit even for a long
    // directory name; the pid and the stamp carry the identity anyway.
    out.truncate(48);
    out
}

/// `xfilter-<instance>-<pid>-<stamp>.log`.
///
/// The pid is the Java process the proxy filters, not the proxy's own: the file
/// answers "which run was this", and the game is what the user thinks of as the
/// run.
fn log_file_name(instance: &str, pid: u32, stamp: &str) -> String {
    format!("xfilter-{}-{pid}-{stamp}.log", sanitized(instance))
}

/// `YYYYMMDD-HHMMSS` in UTC, from a unix timestamp.
///
/// No date crate is linked in for this: the conversion is the standard
/// days-to-civil one, and the stamp only has to sort and read.
fn stamp(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to a civil date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A private directory for one debug session, mode 0700.
fn create_dir() -> std::io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let mut last = None;
    for attempt in 0..16u32 {
        let dir = PathBuf::from(format!("/tmp/aotium-xfilter-debug-{pid}-{nanos}-{attempt}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                last = Some(error);
                break;
            }
        }
    }
    Err(last.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free directory name")
    }))
}

/// Start a debug proxy for one instance.
///
/// `host_display` and `host_auth` are the host's own display and cookie, which
/// only the proxy sees; the game is given the private ones in [`Plan`].
pub fn start(
    instance: &str,
    logs: &Path,
    host_display: &str,
    host_auth: Option<PathBuf>,
) -> Result<(Session, Receiver<Event>)> {
    let dir =
        create_dir().map_err(|error| Error::io(t!("core_xfilter_debug_001").to_string(), error))?;
    // Every failure below has to take the directory with it: a stray 0700
    // directory under /tmp outlives the launcher that made it.
    let cleanup = |dir: &Path| {
        let _ = std::fs::remove_dir_all(dir);
    };

    let socket = dir.join("X21");
    let auth = dir.join("Xauthority");
    let cookie = match aotium_xfilter::xauth::ensure_cookie(&auth, "0") {
        Ok(cookie) => cookie,
        Err(error) => {
            cleanup(&dir);
            return Err(Error::io(t!("core_xfilter_debug_002").to_string(), error));
        }
    };
    // A path-style DISPLAY makes libxcb derive display 0; the number a ":21"
    // spelling would use is written too, so either reading of the name works.
    if let Err(error) = aotium_xfilter::xauth::write_xauth_entry(
        &auth,
        "21",
        aotium_xfilter::xauth::COOKIE_NAME,
        &cookie,
    ) {
        cleanup(&dir);
        return Err(Error::io(t!("core_xfilter_debug_003").to_string(), error));
    }

    // The guest side of the proxy speaks the display name form, not a socket
    // path: a path-style DISPLAY is a *client* convention. A host display that
    // arrives as a path (`/tmp/.X11-unix/X0`) is turned back into `:0` here.
    let upstream = match upstream_display(host_display) {
        Some(upstream) => upstream,
        None => {
            cleanup(&dir);
            return Err(Error::invalid(
                t!("core_xfilter_debug_009", display = host_display).to_string(),
            ));
        }
    };
    let request =
        sandbox::xfilter_request_bytes(upstream.as_ref(), host_auth.as_deref(), &socket, &cookie);

    let binary = std::env::current_exe().map_err(|error| {
        cleanup(&dir);
        Error::io(t!("core_xfilter_debug_004").to_string(), error)
    })?;
    let mut command = Command::new(&binary);
    command
        .arg0(sandbox::X11_FILTER_ARG)
        // Every input arrives on stdin; nothing from this process's environment
        // belongs to the proxy.
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // SAFETY: `pre_exec` runs between fork and exec, where `prctl` is
    // async-signal-safe. The proxy must not outlive the launcher.
    unsafe {
        command.pre_exec(|| {
            let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            cleanup(&dir);
            return Err(Error::io(
                t!("core_xfilter_debug_005", error = error).to_string(),
                error,
            ));
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(error) = stdin.write_all(&request) {
            let _ = child.kill();
            let _ = child.wait();
            cleanup(&dir);
            return Err(Error::io(t!("core_xfilter_debug_006").to_string(), error));
        }
    }

    // The listener is bound and listening in one call, so the socket existing
    // means it accepts connections.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if socket.exists() {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            let detail = read_stderr(&mut child);
            cleanup(&dir);
            return Err(Error::process(
                t!("core_xfilter_debug_007", status = status, detail = detail).to_string(),
            ));
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            cleanup(&dir);
            return Err(Error::process(t!("core_xfilter_debug_008").to_string()));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let proxy_pid = child.id();
    let log = Arc::new(Mutex::new(LogSink::new()));
    let (events, receiver) = mpsc::channel();
    let (game_pid_tx, game_pid_rx) = mpsc::channel::<u32>();

    // The proxy's stderr is its whole operation log: every decision, and every
    // refusal, is printed there.
    let stderr = child.stderr.take();
    if let Some(stderr) = stderr {
        let sink = Arc::clone(&log);
        let events = events.clone();
        std::thread::Builder::new()
            .name("aotium-xfilter-log".into())
            .spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(mut sink) = sink.lock() {
                        sink.push(line.clone());
                    }
                    let _ = events.send(Event::Line(line));
                }
                let _ = events.send(Event::Closed);
            })
            .expect("failed to start the X11 filter log reader");
    }

    // The file waits for the pid: the first lines are printed before the game
    // exists, and the name has to carry it.
    let sink = Arc::clone(&log);
    let events_file = events;
    let instance = instance.to_string();
    let logs = logs.to_path_buf();
    let plan_display = display_of(&socket);
    let auth_for_header = auth.clone();
    std::thread::Builder::new()
        .name("aotium-xfilter-file".into())
        .spawn(move || {
            let Ok(pid) = game_pid_rx.recv() else { return };
            let seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let path = logs.join(log_file_name(&instance, pid, &stamp(seconds)));
            let header = vec![
                format!("===== aotium xfilter: instance {instance}, java pid {pid}"),
                format!("display: {plan_display}"),
                format!("authority: {}", auth_for_header.display()),
                format!("proxy pid: {proxy_pid}"),
                String::new(),
            ];
            if let Ok(mut sink) = sink.lock() {
                if let Err(error) = sink.attach(path.clone(), &header) {
                    eprintln!("aotium xfilter: cannot write {}: {error}", path.display());
                    return;
                }
            }
            let _ = events_file.send(Event::LogFile(path));
        })
        .expect("failed to start the X11 filter log writer");

    Ok((
        Session {
            plan: Plan {
                display: display_of(&socket),
                auth,
            },
            proxy_pid,
            game_pid: game_pid_tx,
            log,
            child,
            dir,
        },
        receiver,
    ))
}

/// The `DISPLAY` value that names `socket`: xcb connects to an absolute path
/// directly instead of looking the name up under `/tmp/.X11-unix`.
fn display_of(socket: &Path) -> String {
    socket.to_string_lossy().into_owned()
}

/// Turn a host `DISPLAY` into the form the proxy's upstream connection parses.
///
/// `socket::parse_display` accepts `:N`, `host:N` and `unix:N`, but not a bare
/// path; a session that exports `/tmp/.X11-unix/X0` is the common Unix spelling
/// of `:0`, and libxcb accepts both.
fn upstream_display(display: &str) -> Option<String> {
    let trimmed = display.trim();
    if trimmed.contains(':') {
        return Some(trimmed.to_string());
    }
    let name = Path::new(trimmed).file_name()?.to_str()?;
    let number = name.strip_prefix('X')?;
    number.parse::<u16>().ok()?;
    Some(format!(":{number}"))
}

/// The last few lines a proxy that died printed, for the error message.
fn read_stderr(child: &mut Child) -> String {
    use std::io::Read;
    let Some(mut stderr) = child.stderr.take() else {
        return String::new();
    };
    let mut text = String::new();
    let _ = stderr.read_to_string(&mut text);
    let tail: Vec<&str> = text.lines().rev().take(3).collect();
    tail.into_iter().rev().collect::<Vec<_>>().join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_name_carries_the_instance_and_the_java_pid() {
        let name = log_file_name("1.8.9 Forge", 4242, "20260101-120000");
        assert_eq!(
            name, "xfilter-1.8.9_Forge-4242-20260101-120000.log",
            "{name}"
        );
    }

    #[test]
    fn an_empty_instance_still_yields_a_named_file() {
        let name = log_file_name("", 7, "20260101-120000");
        assert_eq!(name, "xfilter-instance-7-20260101-120000.log", "{name}");
    }

    #[test]
    fn a_long_instance_name_is_truncated_but_the_pid_survives() {
        let name = log_file_name(&"a".repeat(200), 12, "20260101-120000");
        assert!(name.starts_with("xfilter-aaaa"), "{name}");
        assert!(name.contains("-12-"), "{name}");
        assert!(name.len() < 100, "{name}");
    }

    #[test]
    fn the_stamp_is_a_sortable_utc_time() {
        // 2026-01-01T00:00:00Z
        assert_eq!(stamp(1_767_225_600), "20260101-000000");
        // 1970-01-01T00:00:00Z
        assert_eq!(stamp(0), "19700101-000000");
    }

    #[test]
    fn a_path_shaped_host_display_is_rewritten_for_the_proxy() {
        assert_eq!(upstream_display("/tmp/.X11-unix/X0").as_deref(), Some(":0"));
        assert_eq!(upstream_display(":1").as_deref(), Some(":1"));
        assert_eq!(upstream_display("host:0").as_deref(), Some("host:0"));
        assert_eq!(upstream_display("unix:2").as_deref(), Some("unix:2"));
        assert_eq!(upstream_display("/nonsense"), None);
    }

    #[test]
    fn a_path_display_is_the_socket_itself() {
        assert_eq!(
            display_of(Path::new("/tmp/aotium-xfilter-debug-1-2-0/X21")),
            "/tmp/aotium-xfilter-debug-1-2-0/X21"
        );
    }
}
