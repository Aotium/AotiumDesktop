//! The pinned TinyRemapper, the tool that rewrites every class name in a jar.
//!
//! Fabric publishes a self-contained `-fat.jar` (TinyRemapper plus mapping-io,
//! ASM and their dependencies) to its own Maven, so there is no per-platform
//! build and no GitHub proxy: one URL, one hash, one file for every machine.
//! [`VERSION`], [`URL`] and [`SHA256`] are pinned together and the hash is
//! checked against the streamed bytes, exactly like the Java and aria2
//! downloads.
//!
//! What lands on disk is `<data>/依赖/tiny-remapper/tiny-remapper.jar`. The file
//! name carries no version: the jar's own manifest does, and [`probe`] reads it
//! without starting a JVM, so the card can say what is installed before the JDK
//! is even there. Nothing here needs a runtime; running the tool is the caller's
//! business.
//!
//! Nothing here touches the UI: `spawn_install` runs on its own thread and
//! reports over a channel, exactly like the game, Java and aria2 downloaders.

use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::http::shorten;

/// The TinyRemapper release the pinned jar was cut from.
pub const VERSION: &str = "0.15.0";

/// Where the jar is installed: `<data>/依赖/tiny-remapper`, beside `java` and
/// `aria2`.
pub const DIRECTORY: &str = "tiny-remapper";

/// The name the pinned jar is stored under, version-independent so an update
/// replaces it in place.
pub const FILE: &str = "tiny-remapper.jar";

/// Fabric's Maven, the project's own publication. Not `github.com`, so none of
/// the proxy rewriting applies.
pub const URL: &str =
    "https://maven.fabricmc.net/net/fabricmc/tiny-remapper/0.15.0/tiny-remapper-0.15.0-fat.jar";

/// Size of the pinned `-fat.jar`, from the Maven listing.
pub const SIZE: u64 = 842_817;

/// SHA-256 of the pinned `-fat.jar`.
pub const SHA256: &str = "ca93f562ab05daea928c7b89a355188c068d6154c9f7f485e8704dbaf35bfd44";

/// The main class the manifest must point at.
const MAIN_CLASS: &str = "net.fabricmc.tinyremapper.Main";

/// `<deps>/tiny-remapper`.
pub fn install_dir(deps: &Path) -> PathBuf {
    deps.join(DIRECTORY)
}

/// Where the jar lives once installed.
pub fn jar(deps: &Path) -> PathBuf {
    install_dir(deps).join(FILE)
}

/// The installed jar, if it is there.
pub fn installed(deps: &Path) -> Option<PathBuf> {
    Some(jar(deps)).filter(|path| path.is_file())
}

/// The version the jar's manifest reports, when the jar is a TinyRemapper.
///
/// Reads `META-INF/MANIFEST.MF` and nothing else, so it works without a JVM:
/// the dependency page must be able to describe what is on disk even while the
/// JDK it would run on is still missing.
pub fn probe(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).ok()?;
    let mut manifest = String::new();
    zip.by_name("META-INF/MANIFEST.MF")
        .ok()?
        .read_to_string(&mut manifest)
        .ok()?;
    parse_manifest(&manifest)
}

/// The version out of `META-INF/MANIFEST.MF`.
///
/// The manifest also has to name the TinyRemapper main class: a jar that
/// declares a version but not an entry point would be useless to whatever runs
/// the remap later, and is not something to keep on disk.
pub fn parse_manifest(manifest: &str) -> Option<String> {
    let field = |name: &str| {
        manifest.lines().find_map(|line| {
            let line = line.trim_end_matches('\r');
            line.strip_prefix(name)?
                .trim()
                .strip_prefix(':')
                .map(str::trim)
        })
    };
    let version = field("Implementation-Version")?;
    (field("Main-Class")? == MAIN_CLASS).then(|| version.to_string())
}

/// Whether `installed` predates the pinned [`VERSION`].
///
/// Versions are dotted numbers (`0.15.0`). Anything unreadable counts as
/// current: a hand-built jar is usable, just not something to nag about.
pub fn needs_update(installed: &str) -> bool {
    match (parse_triple(installed), parse_triple(VERSION)) {
        (Some(installed), Some(offered)) => installed < offered,
        _ => false,
    }
}

/// `0.15.0` → `(0, 15, 0)`; missing fields are zero, junk is `None`.
fn parse_triple(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    let patch = parts.next().map_or(Some(0), |part| part.parse().ok())?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// What the worker reports.
#[derive(Debug)]
pub enum Event {
    /// A line for the log pane.
    Log(String),
    /// Bytes so far, bytes expected, and the average speed.
    Progress {
        done: u64,
        total: u64,
        speed: f64,
    },
    /// Downloaded, verified and in place; `version` comes from its manifest.
    Installed {
        version: String,
        path: PathBuf,
    },
    Failed(String),
}

/// Download, verify and install the pinned jar under `<deps>/tiny-remapper`.
pub fn spawn_install(deps: PathBuf) -> Receiver<Event> {
    crate::task::spawn_reporter(
        "aotium-tiny-remapper",
        |error| Event::Failed(error.user_message()),
        move |sender| install(&deps, &sender),
    )
}

fn install(deps: &Path, sender: &Sender<Event>) -> Result<()> {
    let dir = install_dir(deps);
    fs::create_dir_all(&dir)
        .map_err(|error| Error::io(format!("无法创建 {}", dir.display()), error))?;
    let work = dir.join(".incoming.jar");
    let _ = fs::remove_file(&work);

    let client = crate::http::blocking_client(Duration::from_secs(10 * 60))?;
    let _ = sender.send(Event::Log(format!("TinyRemapper：{}", shorten(URL))));
    if let Err(error) = fetch(&client, URL, &work, sender) {
        let _ = fs::remove_file(&work);
        return Err(error);
    }
    if let Err(error) = crate::java::verify(&work, SHA256) {
        let _ = fs::remove_file(&work);
        return Err(error);
    }

    // Verify before replacing: a hash that matched but a manifest that does not
    // name TinyRemapper is not something to leave behind for the remap to trip
    // over later.
    let Some(version) = probe(&work) else {
        let _ = fs::remove_file(&work);
        return Err(Error::invalid(
            "下载结果不是 TinyRemapper（清单里没有 Implementation-Version 或 Main-Class）",
        ));
    };
    let target = jar(deps);
    fs::rename(&work, &target).map_err(|error| {
        let _ = fs::remove_file(&work);
        Error::io(format!("无法写入 {}", target.display()), error)
    })?;
    let _ = sender.send(Event::Installed {
        version,
        path: target,
    });
    Ok(())
}

/// Stream `url` into `dest`, reporting progress as it goes.
fn fetch(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    sender: &Sender<Event>,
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
            let _ = sender.send(Event::Progress {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_jar_is_on_fabric_maven_and_fully_pinned() {
        assert!(
            URL.starts_with("https://maven.fabricmc.net/"),
            "Fabric's Maven is the project's own publication: {URL}"
        );
        assert!(URL.contains(VERSION), "the pinned version is in the URL");
        assert!(URL.ends_with("-fat.jar"), "the fat jar is self-contained");
        assert_eq!(SHA256.len(), 64);
        assert!(SHA256.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn the_installed_path_is_one_fixed_jar() {
        let deps = Path::new("/data/依赖");
        assert_eq!(
            jar(deps),
            Path::new("/data/依赖/tiny-remapper/tiny-remapper.jar")
        );
        assert!(installed(deps).is_none(), "nothing is installed here");
    }

    #[test]
    fn the_manifest_names_the_version_and_the_main_class() {
        let manifest = "Manifest-Version: 1.0\r\nImplementation-Title: TinyRemapper\r\nImplementation-Version: 0.15.0\r\nMain-Class: net.fabricmc.tinyremapper.Main\r\n\r\n";
        assert_eq!(parse_manifest(manifest).as_deref(), Some("0.15.0"));

        // A jar without the entry point is not a TinyRemapper, whatever else it
        // declares.
        let wrong_main = manifest.replace(MAIN_CLASS, "org.example.Main");
        assert!(parse_manifest(&wrong_main).is_none());
        // And one without a version cannot be compared against the pinned one.
        assert!(parse_manifest("Main-Class: net.fabricmc.tinyremapper.Main\r\n").is_none());
    }

    #[test]
    fn manifest_fields_survive_the_crlf_and_extra_spaces() {
        let manifest = "Manifest-Version: 1.0\r\nImplementation-Version:  0.15.0 \r\nMain-Class: net.fabricmc.tinyremapper.Main\r\n";
        assert_eq!(parse_manifest(manifest).as_deref(), Some("0.15.0"));
    }

    #[test]
    fn newer_versions_replace_older_ones() {
        assert!(needs_update("0.14.1"));
        assert!(!needs_update(VERSION));
        assert!(!needs_update("0.15.1"), "a newer jar is not downgraded");
        assert!(
            !needs_update("unreadable"),
            "a hand-built jar is left alone"
        );
    }

    #[test]
    #[ignore = "network: downloads the pinned TinyRemapper from Fabric's Maven"]
    fn live_install_produces_the_pinned_jar() {
        let tmp = tempfile::tempdir().unwrap();
        let events = spawn_install(tmp.path().to_path_buf());
        let mut installed = None;
        while let Ok(event) = events.recv_timeout(Duration::from_secs(600)) {
            match event {
                Event::Installed { version, path } => {
                    installed = Some((version, path));
                    break;
                }
                Event::Failed(message) => panic!("TinyRemapper install failed: {message}"),
                Event::Log(line) => eprintln!("{line}"),
                Event::Progress { .. } => {}
            }
        }
        let (version, path) = installed.expect("an Installed event");
        assert_eq!(version, VERSION);
        assert!(path.is_file(), "{}", path.display());
        assert_eq!(probe(&path).as_deref(), Some(VERSION));
    }

    #[test]
    fn the_manifest_is_read_from_a_real_jar() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("tiny-remapper.jar");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        zip.start_file(
            "META-INF/MANIFEST.MF",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(
            b"Manifest-Version: 1.0\r\nImplementation-Version: 0.15.0\r\nMain-Class: net.fabricmc.tinyremapper.Main\r\n",
        )
        .unwrap();
        zip.finish().unwrap();

        assert_eq!(probe(&path).as_deref(), Some(VERSION));
        // A file that is not a zip is a broken install, not a version.
        let junk = tmp.path().join("junk.jar");
        fs::write(&junk, b"not a jar").unwrap();
        assert!(probe(&junk).is_none());
    }
}
