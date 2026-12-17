//! The Arthas card on the 依赖 page.
//!
//! Arthas is optional: nothing in the launch path needs it, and the debug menu
//! is the only consumer. The card checks `release.json`, downloads the newest
//! archive and never blocks an install. [`crate::arthas`] owns the manifest,
//! hash and extraction; this module only mirrors the result into the state the
//! page draws.

use super::*;

/// What the Arthas card shows.
#[derive(Debug, Clone, Default)]
pub struct ArthasUi {
    /// The installed revision, path and download state.
    pub dep: Dependency,
    /// The newest release named by `release.json`, once it has been read.
    pub latest: Option<crate::arthas::Release>,
    /// An update check is in flight.
    pub fetching: bool,
    /// Why the last update check failed, until another one succeeds.
    pub latest_error: Option<String>,
}

impl ArthasUi {
    /// Whether the newest release is a newer build than the installed tree.
    pub fn update_available(&self) -> bool {
        let (Some(installed), Some(latest)) = (self.dep.installed.as_deref(), self.latest.as_ref())
        else {
            return false;
        };
        latest.is_newer_than(installed)
    }
}

impl App {
    /// Re-read the installed revision. One marker read, nothing else.
    pub fn refresh_arthas(&mut self) {
        let Some(path) = crate::arthas::installed(&self.env.dependencies) else {
            self.pages.arthas.dep.installed = None;
            self.pages.arthas.dep.path = None;
            return;
        };
        self.pages.arthas.dep.installed = crate::arthas::revision(&self.env.dependencies);
        // A directory that has the two jars but no readable version is still
        // usable for attach; keep the path and let the card offer a reinstall.
        self.pages.arthas.dep.path = Some(path);
    }

    /// Ask the loop for the newest Aotium/Arthas `release.json`.
    pub fn start_arthas_check(&mut self) {
        if self.pages.arthas.fetching || self.pages.arthas.dep.downloading {
            return;
        }
        let proxy = self.config.settings.github_proxy.clone();
        self.pages.arthas.fetching = true;
        self.pages.arthas.latest_error = None;
        self.log(t!("core_app_arthas_001").to_string());
        self.request(Effect::FetchArthasLatest { proxy });
    }

    /// Download the newest release, through the configured GitHub proxy.
    ///
    /// Without a manifest there is nothing whose hash could be checked, so the
    /// card starts an update check instead of guessing a URL.
    pub fn start_arthas_install(&mut self) {
        if self.pages.arthas.dep.downloading {
            return;
        }
        let Some(release) = self.pages.arthas.latest.clone() else {
            self.start_arthas_check();
            return;
        };
        let proxy = self.config.settings.github_proxy.clone();
        self.pages.arthas.dep.begin();
        self.feed.status = t!("core_app_arthas_002", arg1 = release.version).to_string();
        self.log(t!("core_app_arthas_003", arg1 = release.version).to_string());
        self.request(Effect::InstallArthas { proxy, release });
    }

    /// Apply a report from the update check.
    pub fn handle_arthas_latest_event(&mut self, event: crate::arthas::LatestEvent) {
        use crate::arthas::LatestEvent;
        match event {
            LatestEvent::Log(line) => self.log(line),
            LatestEvent::Latest(release) => {
                self.pages.arthas.fetching = false;
                self.pages.arthas.latest_error = None;
                let installed = self.pages.arthas.dep.installed.clone();
                if let Some(installed) = installed {
                    if release.is_newer_than(&installed) {
                        self.log(
                            t!(
                                "core_app_arthas_004",
                                arg1 = release.version,
                                installed = installed
                            )
                            .to_string(),
                        );
                    } else {
                        self.log(t!("core_app_arthas_005", arg1 = release.version).to_string());
                    }
                } else {
                    self.log(t!("core_app_arthas_006", arg1 = release.version).to_string());
                }
                self.pages.arthas.latest = Some(release);
            }
            LatestEvent::Failed(message) => {
                self.pages.arthas.fetching = false;
                self.pages.arthas.latest_error = Some(message.clone());
                self.log(t!("core_app_arthas_007", message = message).to_string());
            }
        }
    }

    /// Apply a report from the Arthas downloader.
    pub fn handle_arthas_install_event(&mut self, event: crate::arthas::InstallEvent) {
        use crate::arthas::InstallEvent;
        match event {
            InstallEvent::Log(line) => self.log(line),
            InstallEvent::Progress { done, total, speed } => {
                self.pages.arthas.dep.progress = (done, total, speed);
                self.feed.status = t!(
                    "core_app_arthas_008",
                    arg1 = self.pages.arthas.dep.progress_text()
                )
                .to_string();
            }
            InstallEvent::Installed { version, path } => {
                self.pages
                    .arthas
                    .dep
                    .mark_installed(version.clone(), path.clone());
                self.pages.arthas.dep.message =
                    Some(t!("core_app_arthas_009", version = version).to_string());
                self.feed.status = t!("core_app_arthas_010", version = version).to_string();
                self.log(
                    t!(
                        "core_app_arthas_013",
                        version = version,
                        arg1 = path.display()
                    )
                    .to_string(),
                );
            }
            InstallEvent::Failed(message) => {
                self.pages.arthas.dep.mark_failed(message.clone());
                self.feed.status = t!("core_app_arthas_011").to_string();
                self.log(t!("core_app_arthas_012", message = message).to_string());
            }
        }
    }
}
