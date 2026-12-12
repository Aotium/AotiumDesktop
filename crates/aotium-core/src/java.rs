//! The one Java runtime this launcher offers: the Java 28 EA **JDK**.
//!
//! Only one feature version is offered. The launch shims (the applet renamer,
//! the LaunchWrapper entry point, the netty workaround, the ASCII natives
//! mirror) are only tested on 28, and an AOT cache only replays on the JVM that
//! wrote it, so shipping a picker of older runtimes would only invite launches
//! that fail in ways the shims cannot explain.
//!
//! It is a JDK, not a JRE: everything that looks inside the running game needs
//! the tools a JRE does not ship — `jdk.attach` for attaching a diagnostic
//! agent, `jcmd`/`jps` for finding the process, `javac` and `javadoc` for the
//! class-file work. A JRE of the same build cannot do any of that, so one is
//! never offered and a leftover one is treated as an outdated install.
//!
//! Metadata comes from Adoptium's public v3 `feature_releases/28/ea` endpoint,
//! which hands out the file name, the size and the SHA-256 in a single request;
//! the artifact itself comes from the GitHub release that API points at —
//! optionally through a GitHub proxy the user types in, because `github.com` is
//! not reliably reachable from everywhere.
//!
//! Every download is hashed while it streams and the hash has to match the API's,
//! so a proxy cannot quietly serve something else. What lands on disk is the
//! archive's single top-level directory, moved to `<data>/依赖/java/<version>/`
//! so that `bin/java` sits right below it.
//!
//! Nothing here touches the UI or the app state: `spawn_*` runs on its own
//! thread and reports over a channel, exactly like the game download worker.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use crate::error::{Error, Result};
use crate::fsutil::{mark_executable, sha256_file};
use crate::http::shorten;
use std::time::{Duration, Instant};

use serde::Deserialize;

/// The one feature version the picker offers.
///
/// 28 is still early access, so it is fetched from Adoptium's
/// `feature_releases` endpoint rather than `/assets/latest`, and there is no
/// mirror of it: the artifact comes from the GitHub release the API names.
/// When it ships GA, this constant and [`api_ea_url`] are the whole change.
pub const FEATURE: u32 = 28;

/// Adoptium's own metadata API.
pub const API_BASE: &str = "https://api.adoptium.net/v3";

/// One runtime the API knows about, plus where to fetch it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runtime {
    /// The feature version this runtime satisfies (`21` for `21.0.13+9`).
    pub major: u32,
    /// `jdk-28+23-ea-beta`, the API's name for the release.
    pub release: String,
    /// The archive's file name, e.g. `OpenJDK28U-jdk_x64_linux_hotspot_….tar.gz`.
    pub name: String,
    pub size: u64,
    /// Lowercase hex SHA-256 of the archive, as published by the API.
    pub sha256: String,
    /// The GitHub release asset the API links to. The only source: there is no
    /// mirror of the EA build.
    pub link: String,
}

impl Runtime {
    /// `28+23-ea-beta` — what the picker shows.
    ///
    /// The API names every release `jdk-<version>`; dropping the prefix leaves
    /// the spelling `java -version` prints, so the number in the picker is the
    /// number the user can compare against the runtime on disk.
    pub fn version(&self) -> String {
        self.release
            .strip_prefix("jdk-")
            .unwrap_or(&self.release)
            .to_string()
    }
}

/// The OS and architecture names Adoptium uses for this build.
///
/// `mac` and `x64` are Adoptium's spellings, not the platform's: `macos` and
/// `x86_64` are rejected by the API.
pub fn platform() -> (&'static str, &'static str) {
    let os = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "mac",
        _ => "linux",
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        "x86" => "x32",
        "arm" => "arm",
        "powerpc64" => "ppc64le",
        "s390x" => "s390x",
        "riscv64" => "riscv64",
        _ => "x64",
    };
    (os, arch)
}

/// The URL for the early-access release.
///
/// `/assets/latest/28` is empty until 28 ships GA; EA builds are only exposed
/// through `feature_releases/<feature>/ea`.
pub fn api_ea_url(feature: u32, (os, arch): (&str, &str)) -> String {
    format!(
        "{API_BASE}/assets/feature_releases/{feature}/ea\
         ?os={os}&architecture={arch}&image_type=jdk&vendor=eclipse&heap_size=normal&project=jdk\
         &page=0&page_size=1&sort_method=DATE&sort_order=DESC"
    )
}

pub use crate::http::normalize_proxy;

/// Every URL to try for `runtime`, in order.
///
/// The GitHub release is the only source, so the list is the direct link plus,
/// when the user typed a proxy, the two spellings proxies expect in front of it.
/// The direct link stays last: a proxy that is down is a slow download rather
/// than a dead end.
pub fn candidates(runtime: &Runtime, proxy: &str) -> Vec<String> {
    crate::http::github_candidates(&runtime.link, proxy)
}

/// Where one runtime lives: `data/依赖/java/<version>`, e.g. `…/28+23-ea-beta`.
///
/// Named by version rather than by feature version, so an older build of the same
/// feature is a different directory and can be kept or pruned knowingly.
pub fn install_dir(runtimes: &Path, version: &str) -> PathBuf {
    runtimes.join(version)
}

/// The feature version a runtime directory name belongs to (`28+23-ea-beta` → 28).
pub fn major_of(name: &str) -> Option<u32> {
    let digits: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// One runtime directory this launcher found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub major: u32,
    /// The directory name, i.e. the version spelling (`28+23-ea-beta`).
    pub version: String,
    pub java: PathBuf,
    /// Whether the directory is a JDK. A JRE of the same build has the same
    /// directory name and the same `bin/java`, so this is what tells a leftover
    /// JRE from the install the launcher now needs.
    pub jdk: bool,
    /// Whether the directory has the spelling [`install_dir`] writes. A
    /// hand-made `依赖/java/28` is usable but not the launcher's to replace.
    pub managed: bool,
}

/// Whether a runtime directory is a JDK.
///
/// `bin/javac` ships only in a JDK, so its presence is the one check that works
/// on every platform without running the JVM.
pub fn is_jdk(dir: &Path) -> bool {
    ["bin/javac", "bin/javac.exe"]
        .into_iter()
        .any(|name| dir.join(name).is_file())
}

/// Every Java 28 runtime directory, newest first.
pub fn installed_runtimes(runtimes: &Path) -> Vec<Installed> {
    let Ok(entries) = fs::read_dir(runtimes) else {
        return Vec::new();
    };
    let mut found: Vec<Installed> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            // A `.incoming-…` work directory is ours, not a runtime.
            if name.starts_with('.') {
                return None;
            }
            let major = major_of(&name)?;
            // Only the one feature version this launcher offers. An old
            // `依赖/java/21` is somebody's copy and is neither shown nor run.
            if major != FEATURE {
                return None;
            }
            let java = java_binary(&entry.path())?;
            Some(Installed {
                major,
                jdk: is_jdk(&entry.path()),
                managed: is_install_dir_name(&name),
                version: name,
                java,
            })
        })
        .collect();
    found.sort_by(|a, b| {
        b.major
            .cmp(&a.major)
            .then_with(|| b.version.cmp(&a.version))
    });
    found
}

/// Whether `latest` is a newer build than `installed`.
///
/// Adoptium's spellings are numeric runs separated by `u`, `.`, `+` and `-`:
/// `28+23-ea-beta`. Comparing the numbers is enough to avoid offering a
/// downgrade when the API lags behind a local build.
pub fn is_newer(latest: &str, installed: &str) -> bool {
    fn numbers(text: &str) -> Vec<u64> {
        let mut values = Vec::new();
        let mut current = String::new();
        for character in text.chars() {
            if character.is_ascii_digit() {
                current.push(character);
            } else if !current.is_empty() {
                values.push(current.parse().unwrap_or(u64::MAX));
                current.clear();
            }
        }
        if !current.is_empty() {
            values.push(current.parse().unwrap_or(u64::MAX));
        }
        values
    }
    match numbers(latest).cmp(&numbers(installed)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        // Same numbers but a different spelling (a rebuilt EA, an LTS suffix):
        // let the user move to what the API currently offers.
        std::cmp::Ordering::Equal => latest != installed,
    }
}

/// Make sure the Java 28 EA JDK is installed, downloading it if needed.
///
/// Used by the forced AOT training: it must not silently fall back to a JRE or
/// an older JVM, because the cache is tied to the exact build and replaying it
/// needs the tools only the JDK has.
pub fn ensure_feature(runtimes: &Path, proxy: &str) -> Result<Installed> {
    if let Some(found) = installed_runtimes(runtimes)
        .into_iter()
        .find(|runtime| runtime.jdk)
    {
        return Ok(found);
    }
    let client = blocking_client()?;
    let (sender, _receiver) = mpsc::channel();
    let url = api_ea_url(FEATURE, platform());
    let text = blocking_fetch(&client, &url, &sender)?;
    let runtime = parse_ea_assets(&text, FEATURE)?;
    let urls = candidates(&runtime, proxy);
    install(&client, runtimes, &runtime, &urls, &sender)?;
    installed_runtimes(runtimes)
        .into_iter()
        .find(|installed| installed.jdk)
        .ok_or_else(|| Error::missing(format!("Java {FEATURE} JDK 安装后没有找到 bin/javac")))
}

/// `bin/java` under an unpacked runtime, if there is one.
pub fn java_binary(dir: &Path) -> Option<PathBuf> {
    ["bin/java", "bin/java.exe"]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
}

/// Fetch the Java 28 EA JDK.
pub fn spawn_list() -> Receiver<Event> {
    spawn(move |sender| {
        let client = blocking_client()?;
        let url = api_ea_url(FEATURE, platform());
        let text = blocking_fetch(&client, &url, &sender)?;
        let runtime = parse_ea_assets(&text, FEATURE)?;
        let _ = sender.send(Event::Listed(vec![runtime]));
        Ok(())
    })
}

/// Download, verify and unpack `runtime` into `runtimes/<version>`.
pub fn spawn_install(runtimes: PathBuf, runtime: Runtime, urls: Vec<String>) -> Receiver<Event> {
    spawn(move |sender| {
        let client = blocking_client()?;
        install(&client, &runtimes, &runtime, &urls, &sender)
    })
}

/// The Java screen's client: the launcher's user agent and TLS policy, with a
/// 15-minute cap on the whole artifact download. Metadata requests override it
/// with a much shorter per-request timeout.
fn blocking_client() -> Result<reqwest::blocking::Client> {
    crate::http::blocking_client(Duration::from_secs(15 * 60))
}

/// What the worker tells the UI.
#[derive(Debug)]
pub enum Event {
    /// The runtime the picker offers (Java 28 EA).
    Listed(Vec<Runtime>),
    Log(String),
    Progress {
        done: u64,
        total: u64,
        speed: f64,
    },
    /// Unpacked and verified; `java` is the executable inside it.
    Installed {
        major: u32,
        version: String,
        java: PathBuf,
    },
    Failed(String),
}

fn install(
    client: &reqwest::blocking::Client,
    runtimes: &Path,
    runtime: &Runtime,
    urls: &[String],
    sender: &Sender<Event>,
) -> Result<()> {
    let dir = install_dir(runtimes, &runtime.version());
    let work = runtimes.join(format!(".incoming-{}", runtime.major));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)
        .map_err(|error| Error::io(format!("无法创建 {}", work.display()), error))?;

    let archive = work.join(&runtime.name);
    let mut last_error = String::new();
    // A file that arrived but did not match is the more useful thing to report,
    // even if a later source failed to connect at all.
    let mut hash_error: Option<String> = None;
    for url in urls {
        let _ = sender.send(Event::Log(format!("下载 {}", shorten(url))));
        match fetch_to(client, url, &archive, runtime.size, sender) {
            Ok(()) => {
                if let Err(error) = verify(&archive, &runtime.sha256) {
                    let _ = sender.send(Event::Log(format!("{error}，换一个来源重试")));
                    hash_error = Some(error.to_string());
                    last_error = "下载结果校验失败".to_string();
                    let _ = fs::remove_file(&archive);
                    continue;
                }
                let _ = sender.send(Event::Log("哈希校验通过".to_string()));
                break;
            }
            Err(error) => {
                let _ = sender.send(Event::Log(format!("{}（{}）", error, shorten(url))));
                last_error = error.to_string();
                let _ = fs::remove_file(&archive);
            }
        }
    }
    if !archive.is_file() {
        let _ = fs::remove_dir_all(&work);
        return Err(match (hash_error, last_error.is_empty()) {
            (Some(hash), _) => Error::network(format!("下载失败：{hash}")),
            (None, true) => Error::network("没有可用的下载地址"),
            (None, false) => Error::network(format!("下载失败：{last_error}")),
        });
    }

    let _ = sender.send(Event::Log("解包…".to_string()));
    let unpacked = work.join("unpacked");
    extract(&archive, &unpacked).map_err(|error| Error::invalid(format!("解包失败：{error}")))?;
    // The archive holds one top-level directory; move it into place so `bin/java`
    // sits directly under the install directory.
    let top = single_entry(&unpacked)
        .map_err(|error| Error::invalid(format!("解包结果异常：{error}")))?;
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|error| Error::io("无法替换旧运行时", error))?;
    }
    fs::create_dir_all(dir.parent().unwrap_or(&dir)).ok();
    fs::rename(&top, &dir)
        .map_err(|error| Error::io(format!("无法安装到 {}", dir.display()), error))?;
    let _ = fs::remove_dir_all(&work);

    let java = java_binary(&dir)
        .ok_or_else(|| Error::missing(format!("{} 里没有 bin/java", dir.display())))?;
    mark_executable(&java);
    // The new build supersedes the older one of the same feature; keeping both
    // would just grow `依赖/java/` with every patch release.
    prune_older(runtimes, runtime.major, &dir, sender);
    let _ = sender.send(Event::Installed {
        major: runtime.major,
        version: runtime.version().to_string(),
        java,
    });
    Ok(())
}

/// Remove other builds of `major`, keeping `keep`.
///
/// Only directories named like the ones this launcher writes are considered:
/// `28+23-ea-beta` (feature+build). A hand-made `依赖/java/28` or
/// `依赖/java/jdk-28` is somebody's own copy — usable for launching, but not
/// the launcher's to delete.
fn prune_older(runtimes: &Path, major: u32, keep: &Path, sender: &Sender<Event>) {
    let Ok(entries) = fs::read_dir(runtimes) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if major_of(&name) != Some(major) || !is_install_dir_name(&name) {
            continue;
        }
        if fs::remove_dir_all(&path).is_ok() {
            let _ = sender.send(Event::Log(format!("移除旧运行时 {name}")));
        }
    }
}

/// Whether `name` is the spelling [`install_dir`] gives a downloaded JDK.
///
/// The one build is `28+23-ea-beta`; a bare `28` is a hand-made directory, not
/// the launcher's to replace.
pub fn is_install_dir_name(name: &str) -> bool {
    major_of(name) == Some(FEATURE) && name.contains('+')
}

/// Stream `url` into `path`, reporting progress as it goes.
fn fetch_to(
    client: &reqwest::blocking::Client,
    url: &str,
    path: &Path,
    expected_size: u64,
    sender: &Sender<Event>,
) -> Result<()> {
    let response = client
        .get(url)
        .send()
        .map_err(|error| Error::network(format!("请求失败：{error}")))?;
    if !response.status().is_success() {
        return Err(Error::network(format!("HTTP {}", response.status())));
    }
    let total = response.content_length().unwrap_or(expected_size);
    let mut file = File::create(path)
        .map_err(|error| Error::io(format!("无法写入 {}", path.display()), error))?;
    let mut done = 0u64;
    let started = Instant::now();
    let mut since = Instant::now();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut reader = response;
    loop {
        let read = reader
            .read(&mut chunk)
            .map_err(|error| Error::network(format!("读取响应失败：{error}")))?;
        if read == 0 {
            break;
        }
        file.write_all(&chunk[..read])
            .map_err(|error| Error::io("写入失败", error))?;
        done += read as u64;
        if since.elapsed() >= Duration::from_millis(200) {
            let elapsed = started.elapsed().as_secs_f64().max(0.001);
            let _ = sender.send(Event::Progress {
                done,
                total,
                speed: done as f64 / elapsed,
            });
            since = Instant::now();
        }
    }
    let _ = sender.send(Event::Progress {
        done,
        total,
        speed: done as f64 / started.elapsed().as_secs_f64().max(0.001),
    });
    file.flush().map_err(|error| Error::io("写入失败", error))?;
    Ok(())
}

/// Lowercase hex SHA-256 of a file.
/// Check a downloaded archive against the hash the API published.
pub fn verify(path: &Path, expected: &str) -> Result<()> {
    let actual = sha256_file(path).map_err(|error| Error::io("无法读取下载结果", error))?;
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        Err(Error::integrity(format!(
            "哈希不匹配（期望 {expected}，实际 {actual}）"
        )))
    }
}

/// Unpack a `.tar.gz` or `.zip` archive into `dest`.
pub fn extract(archive: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    if name.ends_with(".zip") {
        extract_zip(archive, dest)
    } else {
        extract_tar(archive, dest)
    }
}

fn extract_tar(archive: &Path, dest: &Path) -> io::Result<()> {
    let file = File::open(archive)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(BufReader::new(file)));
    // `unpack_in` refuses absolute paths and `..`, so a hostile archive cannot
    // write outside the directory the launcher made for it.
    tar.unpack(dest)
}

fn extract_zip(archive: &Path, dest: &Path) -> io::Result<()> {
    let file = File::open(archive)?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "压缩包里有越界路径（.. 或绝对路径）".to_string(),
            ));
        };
        let target = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::create(&target)?;
        io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

/// The only entry of `dir`, which is what an Adoptium archive unpacks to.
fn single_entry(dir: &Path) -> io::Result<PathBuf> {
    let entries: Vec<PathBuf> = fs::read_dir(dir)?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    match entries.len() {
        1 => Ok(entries.into_iter().next().unwrap()),
        n => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("期望一个顶层目录，实际 {n} 个"),
        )),
    }
}

/// Make `bin/java` runnable. Tar keeps modes, zip on a Windows archive does not.
fn blocking_fetch(
    client: &reqwest::blocking::Client,
    url: &str,
    sender: &Sender<Event>,
) -> Result<String> {
    let outcome = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .and_then(|response| {
            let status = response.status();
            response.text().map(|text| (status, text))
        });
    match outcome {
        Ok((status, text)) if status.is_success() => Ok(text),
        Ok((status, _)) => {
            let _ = sender.send(Event::Log(format!("{url} → HTTP {status}")));
            Err(Error::network(format!("Adoptium API 返回 HTTP {status}")))
        }
        Err(error) => Err(Error::network(format!("无法访问 Adoptium API：{error}"))),
    }
}

/// Pull the runtime out of a `/assets/feature_releases/<feature>/ea` response.
///
/// That endpoint returns releases with a `binaries` array, not the flat
/// one-binary-per-asset shape of `/assets/latest`.
pub fn parse_ea_assets(text: &str, feature: u32) -> Result<Runtime> {
    let releases: Vec<EaRelease> = serde_json::from_str(text)
        .map_err(|error| Error::invalid(format!("Java {feature} EA 的响应无法解析：{error}")))?;
    let release = releases
        .into_iter()
        .next()
        .ok_or_else(|| Error::missing(format!("Adoptium 没有 Java {feature} 的 EA 版本")))?;
    let binary = release
        .binaries
        .into_iter()
        .find(|binary| binary.image_type == "jdk")
        .ok_or_else(|| Error::missing(format!("Adoptium 没有 Java {feature} EA 的 JDK")))?;
    Ok(Runtime {
        major: feature,
        release: release.release_name,
        name: binary.package.name,
        size: binary.package.size,
        sha256: binary.package.checksum,
        link: binary.package.link,
    })
}

#[derive(Debug, Deserialize)]
struct EaRelease {
    release_name: String,
    binaries: Vec<Binary>,
}

#[derive(Debug, Deserialize)]
struct Binary {
    #[serde(default)]
    image_type: String,
    package: Package,
}

#[derive(Debug, Deserialize)]
struct Package {
    name: String,
    size: u64,
    checksum: String,
    link: String,
}

fn spawn<F>(work: F) -> Receiver<Event>
where
    F: FnOnce(Sender<Event>) -> Result<()> + Send + 'static,
{
    crate::task::spawn_reporter(
        "aotium-java",
        |error| Event::Failed(error.user_message()),
        work,
    )
}

#[cfg(test)]
#[path = "java/tests.rs"]
mod tests;
