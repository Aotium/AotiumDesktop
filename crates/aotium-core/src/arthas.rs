//! Attach Arthas to a running game and open its WebUI.
//!
//! Arthas is optional: the launcher does not bundle it, but the dependency page
//! reads the latest Aotium release from its `release.json`, downloads it into
//! `data/dependencies/arthas` and the debug menu attaches that copy. The manifest names
//! the archive, its size and its SHA-256; the download goes through the user's
//! GitHub proxy, is checked against that hash, and is unpacked with its
//! executable bits intact. [`find_home`] also accepts a directory a player
//! unpacked by hand.
//!
//! Two properties matter more than the rest:
//!
//! - **One port per attach.** Arthas used to hard-code 8563 for both the WebUI
//!   and its telnet terminal, so a second launcher (or a second game) could not
//!   attach at all. [`pick_port`] asks the OS for a free loopback port and
//!   passes it to `-http-port`.
//! - **No telnet.** The telnet terminal is plain text with no authentication
//!   and no encryption; the WebUI reaches the same commands. `--telnet-port -1`
//!   turns that listener off, and `-target-ip 127.0.0.1` keeps the remaining
//!   one on the loopback interface.
//!
//! The attach runs `arthas-core.jar` directly rather than `arthas-boot.jar`.
//! Boot probes the *telnet* port before attaching and exits when that port is
//! disabled (`-telnet-port -1`), so it can never honour "HTTP only". Core takes
//! the agent and core jars by path, loads the agent, and exits; the agent keeps
//! the HTTP server inside the game. Nothing here waits on the game, and nothing
//! keeps a child process alive after the call returns.
//!
//! ## Where the attach runs when the game is sandboxed
//!
//! Under bwrap the game lives in its own pid and mount namespaces, but the
//! sandbox deliberately keeps the host's **network** namespace, and the attach
//! only needs three things, all of which work from the host:
//!
//! - the JVM attach file: written into the target's cwd, which the sandbox
//!   bind-mounts at the same path, so host and guest see the same directory;
//! - the target pid: the launcher reports the JVM's **host** pid (see
//!   [`crate::sandbox::wait_for_game_pid`]); the JDK maps it to the inner pid
//!   through `NSpid`, so no in-container pid lookup is needed;
//! - the WebUI port: the agent binds inside the game, but on the shared
//!   network namespace, so `127.0.0.1` on the host reaches it.
//!
//! Running Arthas inside the container would therefore add a second helper
//! mode and a narrower mount set without fixing anything this side cannot
//! already do — and it would still need the host pid to find the JVM. The
//! instability this file used to have was the *wrong* pid reaching the attach:
//! the bwrap helper's pid instead of the game's. [`check_target`] now refuses
//! that before `arthas-core.jar` ever starts, so a degraded pid resolution
//! fails with a named reason instead of a confusing "attach fail".

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::http::shorten;

/// The two jars a release archive ships at its root and an attach needs.
pub const CORE_JAR: &str = "arthas-core.jar";
pub const AGENT_JAR: &str = "arthas-agent.jar";

/// The manifest published beside every Aotium/Arthas release.
///
/// `releases/latest/download/…` follows the newest published release, so the
/// launcher does not have to know a tag in advance. A `github.com` URL, so the
/// user's GitHub proxy applies through [`crate::http::github_candidates`].
pub const MANIFEST_URL: &str =
    "https://github.com/Aotium/Arthas/releases/latest/download/release.json";
/// The archive named by the manifest.
pub const ARCHIVE: &str = "arthas.zip";
/// `<data>/dependencies/arthas`, beside `java`, `aria2` and `tiny-remapper`.
pub const DIRECTORY: &str = "arthas";
/// Records the release version inside the install; the core jar's manifest only
/// knows the upstream `4.3.6`, which is not enough to tell two fork builds
/// apart.
const REVISION_FILE: &str = "aotium-revision.txt";

/// How long `arthas-core.jar` may take to attach and exit.
///
/// Attaching loads a few thousand agent classes into the target; a cold, large
/// modpack on a slow disk can take tens of seconds.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(90);

/// How long the agent may take to start listening after the attach process exits.
const LISTEN_TIMEOUT: Duration = Duration::from_secs(30);

const EXIT_POLL: Duration = Duration::from_millis(100);
const LISTEN_POLL: Duration = Duration::from_millis(200);

const JAVA_EXE: &str = if cfg!(windows) { "java.exe" } else { "java" };

/// What one attach reports.
#[derive(Debug)]
pub enum Event {
    /// A line from the attach process, forwarded to the launcher log.
    Log(String),
    /// The agent is listening; `url` is the WebUI to open.
    Ready { port: u16, url: String },
    /// Nothing is listening; `reason` is user-facing.
    Failed { reason: String },
}

/// One published release, as `release.json` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The fork build, e.g. `4.3.6-aotium.2`.
    pub version: String,
    /// The git tag, e.g. `v4.3.6-aotium.2`.
    pub tag: String,
    /// Size of [`ARCHIVE`], in bytes.
    pub size: u64,
    /// Lowercase hex SHA-256 of [`ARCHIVE`].
    pub sha256: String,
    /// The archive's versioned download URL.
    pub url: String,
}

impl Release {
    /// Whether this release is a newer build than `installed`.
    pub fn is_newer_than(&self, installed: &str) -> bool {
        crate::java::is_newer(&self.version, installed)
    }
}

/// What one update check reports.
#[derive(Debug)]
pub enum LatestEvent {
    /// A line for the log pane.
    Log(String),
    /// The newest release the manifest names.
    Latest(Release),
    /// Every candidate failed; `reason` is user-facing.
    Failed(String),
}

/// The WebUI address for one attach.
pub fn ui_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/ui/")
}

/// Ask the OS for a free loopback port.
///
/// The listener is closed before the port is returned, so there is a small race
/// between this call and Arthas binding it. It is the same race every
/// "pick a free port" helper has; a collision surfaces as Arthas failing to
/// bind, which [`spawn`] reports with its output instead of opening a dead URL.
pub fn pick_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

/// First candidate that holds both `arthas-core.jar` and `arthas-agent.jar`.
///
/// A candidate may be the release directory or one of the jars; an empty path is
/// skipped so an unset setting never turns into a match on the current
/// directory.
pub fn find_home(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    for candidate in candidates {
        if candidate.as_os_str().is_empty() {
            continue;
        }
        let dir = match candidate.file_name() {
            Some(name) if name == CORE_JAR || name == AGENT_JAR => match candidate.parent() {
                Some(parent) => parent.to_path_buf(),
                None => continue,
            },
            _ => candidate,
        };
        if dir.join(CORE_JAR).is_file() && dir.join(AGENT_JAR).is_file() {
            return Some(dir);
        }
    }
    None
}

/// A Java that can perform the attach.
///
/// The launcher's own JDK is preferred: it is the same build the game runs on,
/// so attach behaves like every other JDK-facing feature. A machine without the
/// managed runtime falls back to `JAVA_HOME`, then to `java` on `PATH`; the
/// attach API only needs a JDK 9+.
pub fn java_for_attach(runtimes: &Path) -> PathBuf {
    if let Ok(java) = crate::launch::find_java(runtimes) {
        return java;
    }
    if let Some(home) = std::env::var_os("JAVA_HOME") {
        let exe = PathBuf::from(home).join("bin").join(JAVA_EXE);
        if exe.is_file() {
            return exe;
        }
    }
    PathBuf::from(JAVA_EXE)
}

/// Linux: the target pid must name a live JVM before Arthas is started.
///
/// The launcher reports the JVM's host pid, but that resolution can degrade to
/// the sandbox helper's pid when the JVM never appears in time. Attaching that
/// to `arthas-core.jar` fails with a generic "attach fail" that says nothing
/// about the real cause; checking `/proc` first turns the wrong pid into a
/// direct, named failure.
#[cfg(target_os = "linux")]
fn check_target(pid: u32) -> std::result::Result<(), String> {
    let proc = Path::new("/proc").join(pid.to_string());
    if !proc.exists() {
        return Err(format!("pid {pid} no longer exists"));
    }
    let comm = std::fs::read_to_string(proc.join("comm"))
        .map_err(|error| format!("cannot read the target's comm: {error}"))?;
    let comm = comm.trim_end();
    // The sandboxed game is exec'd from the managed runtime's `bin/java`, so
    // its comm is exactly `java`; the bwrap helper and the X11 filter are
    // re-execs of the launcher binary and never match.
    if comm == "java" {
        return Ok(());
    }
    Err(format!("pid {pid} is `{comm}`, not a Java process"))
}

/// Attach to `pid` and wait until the WebUI port answers.
///
/// Runs on its own thread: attaching starts a JVM and waits for a listener, and
/// neither belongs on the UI loop. Every path sends exactly one `Ready` or
/// `Failed`, so the caller can clear its "in progress" state from the channel.
pub fn spawn(pid: u32, runtimes: PathBuf, home: PathBuf) -> Receiver<Event> {
    let (sender, receiver) = mpsc::channel();
    let thread_sender = sender.clone();
    let started = thread::Builder::new()
        .name("aotium-arthas".into())
        .spawn(move || {
            let sender = thread_sender;
            let port = match pick_port() {
                Ok(port) => port,
                Err(error) => {
                    let _ = sender.send(Event::Failed {
                        reason: t!("core_arthas_001", error = error).to_string(),
                    });
                    return;
                }
            };
            #[cfg(target_os = "linux")]
            if let Err(detail) = check_target(pid) {
                let _ = sender.send(Event::Failed {
                    reason: t!("core_arthas_037", pid = pid, detail = detail).to_string(),
                });
                return;
            }
            let java = java_for_attach(&runtimes);
            let core = home.join(CORE_JAR);
            let agent = home.join(AGENT_JAR);
            let _ = sender.send(Event::Log(
                t!("core_arthas_002", pid = pid, port = port).to_string(),
            ));

            let mut command = Command::new(&java);
            command
                .arg("-jar")
                .arg(&core)
                .arg("-pid")
                .arg(pid.to_string())
                // Core takes the jars by path instead of resolving a home next
                // to itself, which keeps this working when the release lives in
                // `data/dependencies/arthas`.
                .arg("-core")
                .arg(&core)
                .arg("-agent")
                .arg(&agent)
                .arg("-http-port")
                .arg(port.to_string())
                // The telnet terminal is unauthenticated plain text; the WebUI
                // carries the same commands over HTTP.
                .arg("-telnet-port")
                .arg("-1")
                // Keep the one remaining listener on the loopback interface,
                // even if a future Arthas changes its default.
                .arg("-target-ip")
                .arg("127.0.0.1")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // No console window next to the launcher for a helper that only
                // lives a few seconds.
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }

            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    let _ = sender.send(Event::Failed {
                        reason: t!("core_arthas_003", arg1 = java.display(), error = error)
                            .to_string(),
                    });
                    return;
                }
            };

            let output = Arc::new(Mutex::new(String::new()));
            let mut readers = Vec::new();
            if let Some(stdout) = child.stdout.take() {
                readers.push(pump(stdout, sender.clone(), output.clone()));
            }
            if let Some(stderr) = child.stderr.take() {
                readers.push(pump(stderr, sender.clone(), output.clone()));
            }

            let deadline = Instant::now() + ATTACH_TIMEOUT;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Some(status),
                    Ok(None) if Instant::now() < deadline => thread::sleep(EXIT_POLL),
                    Ok(None) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    Err(error) => {
                        let _ = child.kill();
                        let _ = sender.send(Event::Failed {
                            reason: t!("core_arthas_004", error = error).to_string(),
                        });
                        return;
                    }
                }
            };
            for reader in readers {
                let _ = reader.join();
            }
            let text = output.lock().map(|text| text.clone()).unwrap_or_default();
            let Some(status) = status else {
                let _ = sender.send(Event::Failed {
                    reason: t!("core_arthas_005", arg1 = ATTACH_TIMEOUT.as_secs()).to_string(),
                });
                return;
            };
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let failed =
                !status.success() || text.contains("attach fail") || text.contains("[ERROR]");
            if failed {
                // In a cross-mount-namespace attach Arthas may report that the
                // in-target server did not bind even though it did. Probe the
                // port before refusing: a live listener is the real proof.
                let grace = if text.contains("server did NOT start") {
                    Duration::from_secs(2)
                } else {
                    Duration::from_millis(200)
                };
                if wait_listening(address, grace) {
                    let _ = sender.send(Event::Ready {
                        port,
                        url: ui_url(port),
                    });
                    return;
                }
                let _ = sender.send(Event::Failed {
                    reason: t!("core_arthas_006", status = status, arg1 = tail(&text)).to_string(),
                });
                return;
            }

            if wait_listening(address, LISTEN_TIMEOUT) {
                let _ = sender.send(Event::Ready {
                    port,
                    url: ui_url(port),
                });
                return;
            }
            let _ = sender.send(Event::Failed {
                reason: t!(
                    "core_arthas_007",
                    port = port,
                    arg1 = LISTEN_TIMEOUT.as_secs()
                )
                .to_string(),
            });
        });
    if let Err(error) = started {
        let _ = sender.send(Event::Failed {
            reason: t!("core_arthas_008", error = error).to_string(),
        });
    }
    receiver
}

/// Wait until something accepts a loopback connection on `address`.
fn wait_listening(address: SocketAddr, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
            return true;
        }
        thread::sleep(LISTEN_POLL);
    }
    false
}

/// Forward one pipe to the log while keeping the last few kilobytes for failure
/// messages.
fn pump(
    stream: impl Read + Send + 'static,
    sender: Sender<Event>,
    output: Arc<Mutex<String>>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = line.trim_end().to_string();
                    if text.is_empty() {
                        continue;
                    }
                    if let Ok(mut sink) = output.lock() {
                        sink.push_str(&text);
                        sink.push('\n');
                        if sink.len() > 4000 {
                            let cut = sink.len() - 4000;
                            *sink = sink[cut..].to_string();
                        }
                    }
                    let _ = sender.send(Event::Log(text));
                }
            }
        }
    })
}

/// The last few lines of a failed run, short enough for one status/log line.
fn tail(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return t!("core_arthas_009").to_string();
    }
    let mut lines: Vec<&str> = trimmed.lines().rev().take(6).collect();
    lines.reverse();
    lines.join(" / ")
}

/// `<deps>/arthas`.
pub fn install_dir(deps: &Path) -> PathBuf {
    deps.join(DIRECTORY)
}

/// The installed directory, when both jars are there.
pub fn installed(deps: &Path) -> Option<PathBuf> {
    find_home([install_dir(deps)])
}

/// What is installed: the release marker, else the core jar's version.
///
/// A directory unpacked by hand has no marker; its core jar still names the
/// upstream version, which is shown and compared with the next manifest.
pub fn revision(deps: &Path) -> Option<String> {
    let dir = installed(deps)?;
    if let Ok(text) = fs::read_to_string(dir.join(REVISION_FILE)) {
        let text = text.trim();
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    probe_version(&dir.join(CORE_JAR))
}

/// The `Implementation-Version` of an Arthas core jar, read without a JVM.
fn probe_version(core: &Path) -> Option<String> {
    let file = File::open(core).ok()?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).ok()?;
    let mut manifest = String::new();
    zip.by_name("META-INF/MANIFEST.MF")
        .ok()?
        .read_to_string(&mut manifest)
        .ok()?;
    manifest.lines().find_map(|line| {
        line.trim_end_matches('\r')
            .strip_prefix("Implementation-Version")
            .and_then(|rest| rest.trim().strip_prefix(':'))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

/// Pull the archive out of a `release.json` document.
pub fn parse_release(text: &str) -> Result<Release> {
    let manifest: ReleaseManifest = serde_json::from_str(text)
        .map_err(|error| Error::invalid(t!("core_arthas_010", error = error).to_string()))?;
    if manifest.version.trim().is_empty() {
        return Err(Error::invalid(t!("core_arthas_011").to_string()));
    }
    let file = manifest
        .files
        .into_iter()
        .find(|file| file.name == ARCHIVE)
        .ok_or_else(|| Error::missing(t!("core_arthas_012", ARCHIVE = ARCHIVE).to_string()))?;
    let sha256 = file.sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::invalid(t!("core_arthas_013").to_string()));
    }
    if !file.url.starts_with("https://") {
        return Err(Error::invalid(t!("core_arthas_014").to_string()));
    }
    Ok(Release {
        version: manifest.version,
        tag: manifest.tag,
        size: file.size,
        sha256,
        url: file.url,
    })
}

#[derive(Debug, Deserialize)]
struct ReleaseManifest {
    version: String,
    #[serde(default)]
    tag: String,
    files: Vec<ReleaseFile>,
}

#[derive(Debug, Deserialize)]
struct ReleaseFile {
    name: String,
    size: u64,
    sha256: String,
    url: String,
}

/// What one download reports.
#[derive(Debug)]
pub enum InstallEvent {
    /// A line for the log pane.
    Log(String),
    /// Bytes so far, bytes expected, and the average speed.
    Progress {
        done: u64,
        total: u64,
        speed: f64,
    },
    /// Extracted and in place; `version` is the release's version.
    Installed {
        version: String,
        path: PathBuf,
    },
    Failed(String),
}

/// Fetch and parse `release.json` from the newest Aotium/Arthas release.
///
/// Each candidate is tried in order (the configured proxy first, then a direct
/// connection), because a proxy can answer 200 with an error page instead of
/// the JSON.
pub fn spawn_latest(proxy: String) -> Receiver<LatestEvent> {
    crate::task::spawn_reporter(
        "aotium-arthas-latest",
        |error| LatestEvent::Failed(error.user_message()),
        move |sender| {
            let client = crate::http::blocking_client(Duration::from_secs(60))?;
            let mut last_error = None;
            for url in crate::http::github_candidates(MANIFEST_URL, &proxy) {
                let _ = sender.send(LatestEvent::Log(
                    t!("core_arthas_015", arg1 = shorten(&url)).to_string(),
                ));
                let fetched = crate::http::get_text_blocking(
                    &client,
                    &url,
                    t!("core_arthas_016").as_ref(),
                    |line| {
                        let _ = sender.send(LatestEvent::Log(line));
                    },
                )
                .and_then(|text| parse_release(&text));
                match fetched {
                    Ok(release) => {
                        let _ = sender.send(LatestEvent::Latest(release));
                        return Ok(());
                    }
                    Err(error) => {
                        let _ = sender.send(LatestEvent::Log(
                            t!("core_arthas_017", error = error).to_string(),
                        ));
                        last_error = Some(error);
                    }
                }
            }
            Err(last_error.unwrap_or_else(|| {
                Error::network(t!("core_arthas_018", arg1 = shorten(MANIFEST_URL)).to_string())
            }))
        },
    )
}

/// Download, verify and unpack one release under `<deps>/arthas`.
///
/// `proxy` is the GitHub proxy from the settings page; the direct URL is tried
/// last, exactly like the Java and aria2 downloads. Every candidate is verified
/// against `release.sha256` before it is accepted.
pub fn spawn_install(deps: PathBuf, proxy: String, release: Release) -> Receiver<InstallEvent> {
    crate::task::spawn_reporter(
        "aotium-arthas-install",
        |error| InstallEvent::Failed(error.user_message()),
        move |sender| install(&deps, &proxy, &release, &sender),
    )
}

fn install(
    deps: &Path,
    proxy: &str,
    release: &Release,
    sender: &Sender<InstallEvent>,
) -> Result<()> {
    fs::create_dir_all(deps).map_err(|error| {
        Error::io(
            t!("core_arthas_019", arg1 = deps.display()).to_string(),
            error,
        )
    })?;
    let staging = deps.join(".arthas-incoming");
    let archive = deps.join(".arthas.zip");
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_file(&archive);
    fs::create_dir_all(&staging).map_err(|error| {
        Error::io(
            t!("core_arthas_020", arg1 = staging.display()).to_string(),
            error,
        )
    })?;

    let client = crate::http::blocking_client(Duration::from_secs(10 * 60))?;
    let candidates = crate::http::github_candidates(&release.url, proxy);
    let mut last_error = None;
    let mut downloaded = false;
    for url in &candidates {
        let _ = sender.send(InstallEvent::Log(
            t!("core_arthas_021", arg1 = shorten(url)).to_string(),
        ));
        let fetched = match fetch(&client, url, &archive, release.size, sender) {
            Ok(()) => true,
            Err(error) => {
                let _ = sender.send(InstallEvent::Log(
                    t!("core_arthas_022", error = error).to_string(),
                ));
                last_error = Some(error);
                false
            }
        };
        if fetched {
            // A proxy that answers 200 with an error page is not a download;
            // verify per candidate, so the direct URL still gets its turn.
            match crate::java::verify(&archive, &release.sha256) {
                Ok(()) => {
                    downloaded = true;
                    break;
                }
                Err(error) => {
                    let _ = sender.send(InstallEvent::Log(
                        t!("core_arthas_023", error = error).to_string(),
                    ));
                    last_error = Some(error);
                }
            }
        }
        let _ = fs::remove_file(&archive);
    }
    if !downloaded {
        let _ = fs::remove_dir_all(&staging);
        return Err(last_error.unwrap_or_else(|| {
            Error::network(t!("core_arthas_024", arg1 = shorten(&release.url)).to_string())
        }));
    }
    if let Err(error) = extract_zip(&archive, &staging) {
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let _ = fs::remove_file(&archive);
    if !staging.join(CORE_JAR).is_file() || !staging.join(AGENT_JAR).is_file() {
        let _ = fs::remove_dir_all(&staging);
        return Err(Error::invalid(t!("core_arthas_025").to_string()));
    }
    fs::write(staging.join(REVISION_FILE), &release.version)
        .map_err(|error| Error::io(t!("core_arthas_026").to_string(), error))?;

    let target = install_dir(deps);
    let old = deps.join(".arthas-old");
    let _ = fs::remove_dir_all(&old);
    if target.exists() {
        fs::rename(&target, &old).map_err(|error| {
            let _ = fs::remove_dir_all(&staging);
            Error::io(
                t!("core_arthas_027", arg1 = target.display()).to_string(),
                error,
            )
        })?;
    }
    if let Err(error) = fs::rename(&staging, &target) {
        // Put the previous install back rather than leaving the card pointing
        // at a directory that no longer exists.
        let _ = fs::rename(&old, &target);
        let _ = fs::remove_dir_all(&staging);
        return Err(Error::io(
            t!("core_arthas_028", arg1 = target.display()).to_string(),
            error,
        ));
    }
    let _ = fs::remove_dir_all(&old);
    let _ = sender.send(InstallEvent::Installed {
        version: release.version.clone(),
        path: target,
    });
    Ok(())
}

/// Stream one URL into `dest`, reporting progress as it goes.
fn fetch(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    expected_size: u64,
    sender: &Sender<InstallEvent>,
) -> Result<()> {
    crate::http::download_to_file(client, url, dest, expected_size, |done, total, speed| {
        let _ = sender.send(InstallEvent::Progress { done, total, speed });
    })
}

/// Unpack the distribution, keeping the executable bits `as.sh` needs.
fn extract_zip(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive).map_err(|error| {
        Error::io(
            t!("core_arthas_029", arg1 = archive.display()).to_string(),
            error,
        )
    })?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| Error::invalid(t!("core_arthas_030", error = error).to_string()))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| Error::invalid(t!("core_arthas_031", error = error).to_string()))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err(Error::invalid(t!("core_arthas_032").to_string()));
        };
        let target = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|error| {
                Error::io(
                    t!("core_arthas_033", arg1 = target.display()).to_string(),
                    error,
                )
            })?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                Error::io(
                    t!("core_arthas_034", arg1 = parent.display()).to_string(),
                    error,
                )
            })?;
        }
        let mut out = File::create(&target).map_err(|error| {
            Error::io(
                t!("core_arthas_035", arg1 = target.display()).to_string(),
                error,
            )
        })?;
        std::io::copy(&mut entry, &mut out).map_err(|error| {
            Error::io(
                t!("core_arthas_036", arg1 = target.display()).to_string(),
                error,
            )
        })?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn finds_a_home_from_the_directory_or_the_jar() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CORE_JAR), b"jar").unwrap();
        std::fs::write(dir.path().join(AGENT_JAR), b"jar").unwrap();
        assert_eq!(
            find_home([dir.path().to_path_buf()]),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(
            find_home([dir.path().join(CORE_JAR)]),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(
            find_home([dir.path().join(AGENT_JAR)]),
            Some(dir.path().to_path_buf())
        );
        // Both jars are required: a half-unpacked release is not usable.
        std::fs::remove_file(dir.path().join(AGENT_JAR)).unwrap();
        assert_eq!(find_home([dir.path().to_path_buf()]), None);
        assert_eq!(find_home([dir.path().join("missing")]), None);
        assert_eq!(find_home([PathBuf::new()]), None);
    }

    #[test]
    fn a_picked_port_is_usable_and_not_zero() {
        let port = pick_port().unwrap();
        assert_ne!(port, 0);
        // The listener is closed by the time the port is returned; on a normal
        // machine nothing else has grabbed it in between.
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        assert!(TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_err());
    }

    #[test]
    fn the_webui_address_uses_the_chosen_port() {
        assert_eq!(ui_url(43210), "http://127.0.0.1:43210/ui/");
    }

    const MANIFEST: &str = r#"{
        "version": "4.3.6-aotium.2",
        "tag": "v4.3.6-aotium.2",
        "files": [{
            "name": "arthas.zip",
            "size": 17607373,
            "sha256": "bd275fd83e3fa981b94b6016142aaddb6119d35248e5afdc285f27c770c0400b",
            "url": "https://github.com/Aotium/Arthas/releases/download/v4.3.6-aotium.2/arthas.zip"
        }]
    }"#;

    #[test]
    fn the_release_manifest_names_the_archive_its_size_and_its_hash() {
        assert!(MANIFEST_URL.ends_with("/release.json"), "{MANIFEST_URL}");
        let release = parse_release(MANIFEST).unwrap();
        assert_eq!(release.version, "4.3.6-aotium.2");
        assert_eq!(release.tag, "v4.3.6-aotium.2");
        assert_eq!(release.size, 17_607_373);
        assert_eq!(release.sha256.len(), 64);
        assert!(release.url.ends_with("/arthas.zip"));
        assert!(release.is_newer_than("4.3.6-aotium.1"));
        assert!(!release.is_newer_than("4.3.6-aotium.2"));
    }

    #[test]
    fn a_manifest_without_the_archive_or_a_usable_hash_is_rejected() {
        let no_archive = MANIFEST.replace("arthas.zip", "other.zip");
        assert!(parse_release(&no_archive).is_err());
        let bad_hash = MANIFEST.replace(
            "bd275fd83e3fa981b94b6016142aaddb6119d35248e5afdc285f27c770c0400b",
            "not-a-hash",
        );
        assert!(parse_release(&bad_hash).is_err());
        let plain_http = MANIFEST.replace(
            "https://github.com/Aotium/Arthas/releases/download/v4.3.6-aotium.2/arthas.zip",
            "http://example.invalid/arthas.zip",
        );
        assert!(parse_release(&plain_http).is_err());
    }

    #[test]
    fn an_installed_tree_reports_its_revision_marker() {
        let deps = tempfile::tempdir().unwrap();
        let dir = install_dir(deps.path());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CORE_JAR), b"jar").unwrap();
        fs::write(dir.join(AGENT_JAR), b"jar").unwrap();
        assert_eq!(revision(deps.path()), None, "no marker and no manifest");
        fs::write(dir.join(REVISION_FILE), "4.3.6-aotium.0").unwrap();
        assert_eq!(revision(deps.path()).as_deref(), Some("4.3.6-aotium.0"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_attach_target_must_be_a_live_java_process() {
        // The test binary is not named `java`, and a pid that does not exist
        // cannot be attached to at all; both must be refused before
        // arthas-core.jar is started, so a degraded pid resolution fails with
        // a named reason instead of a generic "attach fail".
        let err = check_target(std::process::id()).unwrap_err();
        assert!(err.contains("not a Java process"), "{err}");
        assert!(check_target(u32::MAX).is_err());
    }

    #[test]
    fn extracting_keeps_executable_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("arthas.zip");
        {
            let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
            zip.start_file(
                "as.sh",
                zip::write::SimpleFileOptions::default().unix_permissions(0o755),
            )
            .unwrap();
            zip.write_all(b"#!/bin/sh\n").unwrap();
            zip.finish().unwrap();
        }
        let out = tmp.path().join("out");
        extract_zip(&archive, &out).unwrap();
        assert_eq!(fs::read(out.join("as.sh")).unwrap(), b"#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(out.join("as.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "as.sh must stay executable");
        }
    }
}
