//! The Arthas card on the 依赖 page.
//!
//! Arthas is optional: nothing in the launch path needs it, and the debug menu
//! is the only consumer. The card checks `release.json`, downloads the newest
//! archive and never blocks an install. [`crate::arthas`] owns the manifest,
//! hash and extraction; this module only mirrors the result into the state the
//! page draws.

use std::path::PathBuf;

use super::*;

/// What the Arthas card shows.
#[derive(Debug, Clone)]
pub struct ArthasUi {
    /// The installed revision, read from the marker (or the core jar's
    /// manifest for a hand-unpacked copy).
    pub installed: Option<String>,
    /// The directory holding `arthas-core.jar` and `arthas-agent.jar`.
    pub path: Option<PathBuf>,
    /// Bytes done, bytes total, and the average speed.
    pub progress: (u64, u64, f64),
    /// A download is in flight.
    pub downloading: bool,
    /// The last download's result, for the card.
    pub message: Option<String>,
    /// The newest release named by `release.json`, once it has been read.
    pub latest: Option<crate::arthas::Release>,
    /// An update check is in flight.
    pub fetching: bool,
    /// Why the last update check failed, until another one succeeds.
    pub latest_error: Option<String>,
}

impl Default for ArthasUi {
    fn default() -> Self {
        ArthasUi {
            installed: None,
            path: None,
            progress: (0, 0, 0.0),
            downloading: false,
            message: None,
            latest: None,
            fetching: false,
            latest_error: None,
        }
    }
}

impl ArthasUi {
    /// `12.3 / 49.6 MiB · 3.1 MiB/s`, or nothing before the first byte.
    pub fn progress_text(&self) -> String {
        let (done, total, speed) = self.progress;
        if total == 0 {
            return String::new();
        }
        format!(
            "{} / {} · {}/s",
            crate::discover::human_size(done),
            crate::discover::human_size(total),
            crate::discover::human_size(speed as u64)
        )
    }

    /// Whether the newest release is a newer build than the installed tree.
    pub fn update_available(&self) -> bool {
        let (Some(installed), Some(latest)) = (self.installed.as_deref(), self.latest.as_ref())
        else {
            return false;
        };
        latest.is_newer_than(installed)
    }
}

impl App {
    /// Re-read the installed revision. One marker read, nothing else.
    pub fn refresh_arthas(&mut self) {
        let Some(path) = crate::arthas::installed(&self.dependencies) else {
            self.arthas.installed = None;
            self.arthas.path = None;
            return;
        };
        self.arthas.installed = crate::arthas::revision(&self.dependencies);
        // A directory that has the two jars but no readable version is still
        // usable for attach; keep the path and let the card offer a reinstall.
        self.arthas.path = Some(path);
    }

    /// Ask the loop for the newest Aotium/Arthas `release.json`.
    pub fn start_arthas_check(&mut self) {
        if self.arthas.fetching || self.arthas.downloading {
            return;
        }
        let proxy = self.settings.github_proxy.clone();
        self.arthas.fetching = true;
        self.arthas.latest_error = None;
        self.log("Arthas：正在检查 Aotium/Arthas 最新版本");
        self.request(Effect::FetchArthasLatest { proxy });
    }

    /// Download the newest release, through the configured GitHub proxy.
    ///
    /// Without a manifest there is nothing whose hash could be checked, so the
    /// card starts an update check instead of guessing a URL.
    pub fn start_arthas_install(&mut self) {
        if self.arthas.downloading {
            return;
        }
        let Some(release) = self.arthas.latest.clone() else {
            self.start_arthas_check();
            return;
        };
        let proxy = self.settings.github_proxy.clone();
        self.arthas.downloading = true;
        self.arthas.progress = (0, 0, 0.0);
        self.arthas.message = None;
        self.status = format!("Arthas {}：开始下载", release.version);
        self.log(format!(
            "Arthas {}（Aotium/Arthas Releases）",
            release.version
        ));
        self.request(Effect::InstallArthas { proxy, release });
    }

    /// Apply a report from the update check.
    pub fn handle_arthas_latest_event(&mut self, event: crate::arthas::LatestEvent) {
        use crate::arthas::LatestEvent;
        match event {
            LatestEvent::Log(line) => self.log(line),
            LatestEvent::Latest(release) => {
                self.arthas.fetching = false;
                self.arthas.latest_error = None;
                let installed = self.arthas.installed.clone();
                if let Some(installed) = installed {
                    if release.is_newer_than(&installed) {
                        self.log(format!(
                            "Arthas：发现新版本 {}（已安装 {installed}）",
                            release.version
                        ));
                    } else {
                        self.log(format!("Arthas：{} 已是最新", release.version));
                    }
                } else {
                    self.log(format!("Arthas：最新版本 {}", release.version));
                }
                self.arthas.latest = Some(release);
            }
            LatestEvent::Failed(message) => {
                self.arthas.fetching = false;
                self.arthas.latest_error = Some(message.clone());
                self.log(format!("Arthas 更新检测失败：{message}"));
            }
        }
    }

    /// Apply a report from the Arthas downloader.
    pub fn handle_arthas_install_event(&mut self, event: crate::arthas::InstallEvent) {
        use crate::arthas::InstallEvent;
        match event {
            InstallEvent::Log(line) => self.log(line),
            InstallEvent::Progress { done, total, speed } => {
                self.arthas.progress = (done, total, speed);
                self.status = format!("Arthas：{}", self.arthas.progress_text());
            }
            InstallEvent::Installed { version, path } => {
                self.arthas.downloading = false;
                self.arthas.progress = (0, 0, 0.0);
                self.arthas.installed = Some(version.clone());
                self.arthas.path = Some(path.clone());
                self.arthas.message = Some(format!("Arthas {version} 已安装"));
                self.status = format!("Arthas {version} 已安装");
                self.log(format!("Arthas {version} → {}", path.display()));
            }
            InstallEvent::Failed(message) => {
                self.arthas.downloading = false;
                self.arthas.progress = (0, 0, 0.0);
                self.arthas.message = Some(message.clone());
                self.status = "Arthas 下载失败".to_string();
                self.log(format!("Arthas 下载失败：{message}"));
            }
        }
    }
}
