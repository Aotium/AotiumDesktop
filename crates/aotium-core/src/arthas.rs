//! Attach Arthas to a running game and open its WebUI.
//!
//! Arthas is optional: the launcher does not bundle it, but the dependency page
//! downloads one pinned Aotium release into `data/依赖/arthas` and the debug
//! menu attaches that copy. The download goes through the user's GitHub proxy,
//! is checked against [`SHA256`], and is unpacked with its executable bits
//! intact. [`find_home`] also accepts a directory a player unpacked by hand.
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

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::http::shorten;

/// The two jars a release archive ships at its root and an attach needs.
pub const CORE_JAR: &str = "arthas-core.jar";
pub const AGENT_JAR: &str = "arthas-agent.jar";

/// Upstream version this fork is based on.
pub const VERSION: &str = "4.3.6";
/// The exact Aotium release the launcher installs.
///
/// Pinned, like every other dependency: the archive is checked against [`SIZE`]
/// and [`SHA256`], and the marker written next to the jars records this string
/// so a future release bumps exactly one constant and the card offers an update.
pub const REVISION: &str = "4.3.6-aotium.1";
/// Where the archive comes from. A `github.com` URL, so the user's GitHub proxy
/// applies through [`crate::http::github_candidates`].
pub const URL: &str =
    "https://github.com/Aotium/Arthas/releases/download/v4.3.6-aotium.1/arthas.zip";
/// Size of the published `arthas.zip`.
pub const SIZE: u64 = 17_608_711;
/// SHA-256 of the published `arthas.zip`.
pub const SHA256: &str = "9e494360d5a9268650868c398dfcdf51fa5edc7a43a260091a36c5d0e15a3725";
/// `<data>/依赖/arthas`, beside `java`, `aria2` and `tiny-remapper`.
pub const DIRECTORY: &str = "arthas";
/// Records [`REVISION`] inside the install; the core jar's manifest only knows
/// the upstream `4.3.6`, which is not enough to tell two fork builds apart.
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
    if let Ok((java, _)) = crate::launch::find_java(runtimes) {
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
                        reason: format!("找不到空闲端口：{error}"),
                    });
                    return;
                }
            };
            let java = java_for_attach(&runtimes);
            let core = home.join(CORE_JAR);
            let agent = home.join(AGENT_JAR);
            let _ = sender.send(Event::Log(format!(
                "Arthas 正在附加到 pid {pid}，WebUI 端口 {port}（已关闭 Telnet）"
            )));

            let mut command = Command::new(&java);
            command
                .arg("-jar")
                .arg(&core)
                .arg("-pid")
                .arg(pid.to_string())
                // Core takes the jars by path instead of resolving a home next
                // to itself, which keeps this working when the release lives in
                // `data/依赖/arthas`.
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
                        reason: format!("无法启动 Arthas（{}）：{error}", java.display()),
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
                            reason: format!("等待 Arthas 退出失败：{error}"),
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
                    reason: format!("Arthas 在 {} 秒内没有完成附加", ATTACH_TIMEOUT.as_secs()),
                });
                return;
            };
            if !status.success() || text.contains("attach fail") || text.contains("[ERROR]") {
                let _ = sender.send(Event::Failed {
                    reason: format!("Arthas 附加失败（退出状态 {status}）：{}", tail(&text)),
                });
                return;
            }

            let started = Instant::now();
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            while started.elapsed() < LISTEN_TIMEOUT {
                if TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok() {
                    let _ = sender.send(Event::Ready {
                        port,
                        url: ui_url(port),
                    });
                    return;
                }
                thread::sleep(LISTEN_POLL);
            }
            let _ = sender.send(Event::Failed {
                reason: format!(
                    "Arthas 已附加，但 WebUI 端口 {port} 在 {} 秒内没有就绪",
                    LISTEN_TIMEOUT.as_secs()
                ),
            });
        });
    if let Err(error) = started {
        let _ = sender.send(Event::Failed {
            reason: format!("无法启动 Arthas 附加线程：{error}"),
        });
    }
    receiver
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
        return "没有输出".to_string();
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
/// upstream version, which is shown and treated as an update to [`REVISION`].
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

/// Whether an installed revision is not the pinned one.
pub fn needs_update(installed: &str) -> bool {
    installed.trim() != REVISION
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
    /// Extracted and in place; `version` is [`REVISION`].
    Installed {
        version: String,
        path: PathBuf,
    },
    Failed(String),
}

/// Download, verify and unpack the pinned Arthas under `<deps>/arthas`.
///
/// `proxy` is the GitHub proxy from the settings page; the direct URL is tried
/// last, exactly like the Java and aria2 downloads.
pub fn spawn_install(deps: PathBuf, proxy: String) -> Receiver<InstallEvent> {
    crate::task::spawn_reporter(
        "aotium-arthas-install",
        |error| InstallEvent::Failed(error.user_message()),
        move |sender| install(&deps, &proxy, &sender),
    )
}

fn install(deps: &Path, proxy: &str, sender: &Sender<InstallEvent>) -> Result<()> {
    fs::create_dir_all(deps)
        .map_err(|error| Error::io(format!("无法创建 {}", deps.display()), error))?;
    let staging = deps.join(".arthas-incoming");
    let archive = deps.join(".arthas.zip");
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_file(&archive);
    fs::create_dir_all(&staging)
        .map_err(|error| Error::io(format!("无法创建 {}", staging.display()), error))?;

    let client = crate::http::blocking_client(Duration::from_secs(10 * 60))?;
    let candidates = crate::http::github_candidates(URL, proxy);
    let mut last_error = None;
    let mut downloaded = false;
    for url in &candidates {
        let _ = sender.send(InstallEvent::Log(format!("Arthas：{}", shorten(url))));
        let fetched = match fetch(&client, url, &archive, sender) {
            Ok(()) => true,
            Err(error) => {
                let _ = sender.send(InstallEvent::Log(format!("下载失败：{error}")));
                last_error = Some(error);
                false
            }
        };
        if fetched {
            // A proxy that answers 200 with an error page is not a download;
            // verify per candidate, so the direct URL still gets its turn.
            match crate::java::verify(&archive, SHA256) {
                Ok(()) => {
                    downloaded = true;
                    break;
                }
                Err(error) => {
                    let _ = sender.send(InstallEvent::Log(format!("校验失败：{error}")));
                    last_error = Some(error);
                }
            }
        }
        let _ = fs::remove_file(&archive);
    }
    if !downloaded {
        let _ = fs::remove_dir_all(&staging);
        return Err(
            last_error.unwrap_or_else(|| Error::network(format!("无法下载 {}", shorten(URL))))
        );
    }
    if let Err(error) = extract_zip(&archive, &staging) {
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let _ = fs::remove_file(&archive);
    if !staging.join(CORE_JAR).is_file() || !staging.join(AGENT_JAR).is_file() {
        let _ = fs::remove_dir_all(&staging);
        return Err(Error::invalid(
            "下载的 Arthas 包里没有 arthas-core.jar 或 arthas-agent.jar",
        ));
    }
    fs::write(staging.join(REVISION_FILE), REVISION)
        .map_err(|error| Error::io("无法写入 Arthas 版本标记", error))?;

    let target = install_dir(deps);
    let old = deps.join(".arthas-old");
    let _ = fs::remove_dir_all(&old);
    if target.exists() {
        fs::rename(&target, &old).map_err(|error| {
            let _ = fs::remove_dir_all(&staging);
            Error::io(format!("无法替换 {}", target.display()), error)
        })?;
    }
    if let Err(error) = fs::rename(&staging, &target) {
        // Put the previous install back rather than leaving the card pointing
        // at a directory that no longer exists.
        let _ = fs::rename(&old, &target);
        let _ = fs::remove_dir_all(&staging);
        return Err(Error::io(format!("无法写入 {}", target.display()), error));
    }
    let _ = fs::remove_dir_all(&old);
    let _ = sender.send(InstallEvent::Installed {
        version: REVISION.to_string(),
        path: target,
    });
    Ok(())
}

/// Stream one URL into `dest`, reporting progress as it goes.
fn fetch(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    sender: &Sender<InstallEvent>,
) -> Result<()> {
    let mut response = client
        .get(url)
        .send()
        .map_err(|error| Error::network(format!("无法访问 {url}：{error}")))?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::network(format!("{url} → HTTP {status}")));
    }
    let total = response.content_length().unwrap_or(SIZE);
    let mut file = File::create(dest)
        .map_err(|error| Error::io(format!("无法写入 {}", dest.display()), error))?;
    let started = Instant::now();
    let mut last = Instant::now();
    let mut done = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|error| Error::network(format!("下载中断：{error}")))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|error| Error::io("无法写入下载结果", error))?;
        done += read as u64;
        if last.elapsed() >= Duration::from_millis(200) {
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            let _ = sender.send(InstallEvent::Progress {
                done,
                total: total.max(done),
                speed: done as f64 / elapsed,
            });
            last = Instant::now();
        }
    }
    file.flush()
        .map_err(|error| Error::io("无法写入下载结果", error))
}

/// Unpack the distribution, keeping the executable bits `as.sh` needs.
fn extract_zip(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive)
        .map_err(|error| Error::io(format!("无法读取 {}", archive.display()), error))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| Error::invalid(format!("无法解析 Arthas 压缩包：{error}")))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| Error::invalid(format!("无法读取压缩包条目：{error}")))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err(Error::invalid("Arthas 压缩包里有越界路径"));
        };
        let target = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|error| Error::io(format!("无法创建 {}", target.display()), error))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| Error::io(format!("无法创建 {}", parent.display()), error))?;
        }
        let mut out = File::create(&target)
            .map_err(|error| Error::io(format!("无法写入 {}", target.display()), error))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|error| Error::io(format!("无法解压 {}", target.display()), error))?;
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

    #[test]
    fn the_pinned_archive_is_a_pinned_aotium_release() {
        assert!(URL.contains(REVISION), "{URL}");
        assert!(URL.ends_with("/arthas.zip"), "{URL}");
        assert_eq!(SHA256.len(), 64);
        assert!(SHA256.chars().all(|c| c.is_ascii_hexdigit()));
        // A compile-time check: this is a constant, and clippy rejects a
        // runtime assertion whose answer can never change.
        const { assert!(SIZE > 0) };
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
        assert!(needs_update("4.3.6-aotium.0"));
        assert!(!needs_update("4.3.6-aotium.1"));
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
