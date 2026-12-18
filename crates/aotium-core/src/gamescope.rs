//! The gamescope AppImage card on the 依赖 page (Linux only).
//!
//! Upstream ValveSoftware/gamescope does not publish binary releases, so this
//! pins the unofficial `pkgforge-dev/gamescope-AppImage` release instead. Its
//! GitHub release assets carry SHA-256 digests, which are pinned here together
//! with the size and URL; every downloaded byte is verified before it replaces
//! the installed AppImage.
//!
//! The AppImage is self-contained enough to run on a normal desktop without a
//! distro package, so it fits the same "download one pinned artifact" model as
//! aria2 and TinyRemapper. We do not execute it during install: running an
//! AppImage can require FUSE or a display server, and the dependency card only
//! needs to know what is on disk. A small revision marker records the pinned
//! version next to the binary.
//!
//! Nothing here touches the UI: `spawn_install` runs on its own thread and
//! reports over a channel, exactly like the other dependency downloaders.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::http::shorten;

/// The gamescope package release this pin was taken from.
pub const VERSION: &str = "3.17.0-1";

/// The release tag on pkgforge-dev/gamescope-AppImage.
///
/// The tag includes a build timestamp, so it is part of the fixed asset URL.
pub const RELEASE_TAG: &str = "3.17.0-1@2026-12-02_1796197122";

/// Where the AppImage is installed: `<data>/dependencies/gamescope`.
pub const DIRECTORY: &str = "gamescope";

/// The installed AppImage's fixed name.
pub const FILE: &str = "gamescope.AppImage";

/// Records the pinned package version beside the AppImage.
const REVISION_FILE: &str = "aotium-revision.txt";

/// The Linux architectures with a pinned AppImage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    LinuxX64,
    LinuxArm64,
}

impl Target {
    /// The build for the machine this launcher is running on.
    pub fn current() -> Option<Target> {
        match std::env::consts::ARCH {
            "x86_64" => Some(Target::LinuxX64),
            "aarch64" => Some(Target::LinuxArm64),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Target::LinuxX64 => "Linux x86_64",
            Target::LinuxArm64 => "Linux aarch64",
        }
    }
}

/// One pinned AppImage download.
///
/// `sha256` is the GitHub release asset digest; the downloaded file is checked
/// against it before installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Build {
    pub target: Target,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// Every pinned build.
///
/// Source: `pkgforge-dev/gamescope-AppImage` release tag
/// `3.17.0-1@2026-12-02_1796197122`; sizes and SHA-256 digests are the values
/// published by the GitHub Releases API for those assets.
pub const BUILDS: [Build; 2] = [
    Build {
        target: Target::LinuxX64,
        url: "https://github.com/pkgforge-dev/gamescope-AppImage/releases/download/3.17.0-1%402026-12-02_1796197122/gamescope-3.17.0-1-anylinux-x86_64.AppImage",
        size: 43_584_442,
        sha256: "ec783ac62e5c556ff5ae7214cbff2284218f57f0b5d8cb3509a78f2ceedc8524",
    },
    Build {
        target: Target::LinuxArm64,
        url: "https://github.com/pkgforge-dev/gamescope-AppImage/releases/download/3.17.0-1%402026-12-02_1796197122/gamescope-3.17.0-1-anylinux-aarch64.AppImage",
        size: 40_235_072,
        sha256: "cf6e2bf873281430d207b72e7cf060c8c6d2bf5472ad12fef2b363b12f7b0849",
    },
];

/// The build for this machine, if there is one.
pub fn build() -> Option<Build> {
    let target = Target::current()?;
    BUILDS.iter().copied().find(|build| build.target == target)
}

/// `<deps>/gamescope`.
pub fn install_dir(deps: &Path) -> PathBuf {
    deps.join(DIRECTORY)
}

/// Where the AppImage lives once installed.
pub fn binary(deps: &Path) -> PathBuf {
    install_dir(deps).join(FILE)
}

/// The installed AppImage, if it is there.
pub fn installed(deps: &Path) -> Option<PathBuf> {
    let path = binary(deps);
    path.is_file().then_some(path)
}

/// The installed version marker, when readable.
pub fn revision(deps: &Path) -> Option<String> {
    let text = fs::read_to_string(install_dir(deps).join(REVISION_FILE)).ok()?;
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Whether `installed` predates the pinned [`VERSION`].
///
/// Package versions look like `3.17.0-1`; comparison uses the numeric parts,
/// and an unreadable marker is left alone rather than nagged about.
pub fn needs_update(installed: &str) -> bool {
    installed
        .chars()
        .any(|character| character.is_ascii_digit())
        && crate::java::is_newer(VERSION, installed)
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
    /// Downloaded, verified and in place.
    Installed {
        version: String,
        path: PathBuf,
    },
    Failed(String),
}

/// Download, verify and install `build` under `<deps>/gamescope`.
pub fn spawn_install(deps: PathBuf, build: Build, proxy: String) -> Receiver<Event> {
    crate::task::spawn_reporter(
        "aotium-gamescope",
        |error| Event::Failed(error.user_message()),
        move |sender| install(&deps, build, &proxy, &sender),
    )
}

fn install(deps: &Path, build: Build, proxy: &str, sender: &Sender<Event>) -> Result<()> {
    let dir = install_dir(deps);
    fs::create_dir_all(&dir).map_err(|error| {
        Error::io(
            t!("core_gamescope_001", arg1 = dir.display()).to_string(),
            error,
        )
    })?;
    let work = dir.join(".incoming.AppImage");
    let marker = dir.join(".incoming-revision.txt");
    let _ = fs::remove_file(&work);
    let _ = fs::remove_file(&marker);

    let client = crate::http::blocking_client(Duration::from_secs(10 * 60))?;
    let mut last_error = None;
    let mut verified = false;
    for url in crate::http::github_candidates(build.url, proxy) {
        let _ = sender.send(Event::Log(
            t!("core_gamescope_003", arg1 = shorten(&url)).to_string(),
        ));
        if let Err(error) = fetch(&client, &url, &work, build.size, sender) {
            last_error = Some(error);
            let _ = fs::remove_file(&work);
            continue;
        }
        // Verify per candidate: a proxy that answers 200 with an error page
        // must not stop the direct URL from getting its turn.
        match crate::java::verify(&work, build.sha256) {
            Ok(()) => {
                verified = true;
                break;
            }
            Err(error) => {
                let _ = sender.send(Event::Log(
                    t!("core_gamescope_007", error = error).to_string(),
                ));
                last_error = Some(error);
                let _ = fs::remove_file(&work);
            }
        }
    }
    if !verified {
        let _ = fs::remove_file(&work);
        return Err(last_error.unwrap_or_else(|| {
            Error::network(t!("core_gamescope_008", arg1 = shorten(build.url)).to_string())
        }));
    }
    if !is_elf(&work) {
        let _ = fs::remove_file(&work);
        return Err(Error::invalid(t!("core_gamescope_005").to_string()));
    }

    fs::write(&marker, VERSION).map_err(|error| {
        let _ = fs::remove_file(&work);
        Error::io(
            t!("core_gamescope_006", arg1 = marker.display()).to_string(),
            error,
        )
    })?;
    let target = binary(deps);
    crate::fsutil::mark_executable(&work);
    if let Err(error) = fs::rename(&work, &target) {
        let _ = fs::remove_file(&work);
        let _ = fs::remove_file(&marker);
        return Err(Error::io(
            t!("core_gamescope_006", arg1 = target.display()).to_string(),
            error,
        ));
    }
    let revision = dir.join(REVISION_FILE);
    if let Err(error) = fs::rename(&marker, &revision) {
        let _ = fs::remove_file(&target);
        let _ = fs::remove_file(&marker);
        return Err(Error::io(
            t!("core_gamescope_006", arg1 = revision.display()).to_string(),
            error,
        ));
    }
    let _ = sender.send(Event::Installed {
        version: VERSION.to_string(),
        path: target,
    });
    Ok(())
}

/// Stream `url` into `dest`, reporting progress as it goes.
fn fetch(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    expected: u64,
    sender: &Sender<Event>,
) -> Result<()> {
    crate::http::download_to_file(client, url, dest, expected, |done, total, speed| {
        let _ = sender.send(Event::Progress { done, total, speed });
    })
}

/// Whether the file starts with the ELF magic.
fn is_elf(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok_and(|()| magic == *b"\x7fELF")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_build_is_pinned_and_on_github() {
        assert_eq!(BUILDS.len(), 2);
        for build in BUILDS {
            assert!(
                build
                    .url
                    .starts_with("https://github.com/pkgforge-dev/gamescope-AppImage/"),
                "{}",
                build.url
            );
            assert!(
                build.url.replace("%40", "@").contains(RELEASE_TAG),
                "{}",
                build.url
            );
            assert!(build.url.ends_with(".AppImage"), "{}", build.url);
            assert_eq!(build.sha256.len(), 64, "{} has no pinned sha256", build.url);
            assert!(build.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(build.size > 0);
        }
    }

    #[test]
    fn every_target_has_exactly_one_build() {
        for target in [Target::LinuxX64, Target::LinuxArm64] {
            let count = BUILDS.iter().filter(|b| b.target == target).count();
            assert_eq!(count, 1, "{target:?}");
        }
    }

    #[test]
    fn this_machine_has_a_build() {
        let build = build().expect("a pinned build for this Linux architecture");
        assert_eq!(build.target, Target::current().unwrap());
    }

    #[test]
    fn the_installed_path_is_one_fixed_appimage() {
        let deps = Path::new("/data/dependencies");
        assert_eq!(
            binary(deps),
            Path::new("/data/dependencies/gamescope/gamescope.AppImage")
        );
        assert!(installed(deps).is_none(), "nothing is installed here");
        assert!(revision(deps).is_none());
    }

    #[test]
    fn the_revision_marker_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = install_dir(tmp.path());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE), b"x").unwrap();
        assert!(installed(tmp.path()).is_some());
        assert!(revision(tmp.path()).is_none());

        fs::write(dir.join(REVISION_FILE), format!("{VERSION}\n")).unwrap();
        assert_eq!(revision(tmp.path()).as_deref(), Some(VERSION));
    }

    #[test]
    fn newer_versions_replace_older_ones() {
        assert!(needs_update("3.16.0"));
        assert!(needs_update("3.17.0"));
        assert!(!needs_update(VERSION));
        assert!(!needs_update("3.17.0-2"));
        assert!(!needs_update("3.17.1"));
        assert!(!needs_update("unreadable"));
    }

    #[test]
    fn the_appimage_magic_is_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app");
        fs::write(&path, b"not an elf").unwrap();
        assert!(!is_elf(&path));
        fs::write(&path, b"\x7fELFrest").unwrap();
        assert!(is_elf(&path));
    }
}
