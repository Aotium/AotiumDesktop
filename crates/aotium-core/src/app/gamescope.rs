//! The gamescope card on the 依赖 page (Linux only).
//!
//! One pinned AppImage per Linux architecture, no picker. Installing it is
//! independent of launching: nothing in the launch path requires gamescope yet,
//! so the card never blocks an install or a game launch. [`crate::gamescope`]
//! owns the URL, digest and verification; this module mirrors the result into
//! the state the page draws.

use super::*;

/// What the gamescope card shows.
#[derive(Debug, Clone)]
pub struct GamescopeUi {
    /// The installed revision, path and download state.
    pub dep: Dependency,
    /// The pinned build for this machine, if there is one.
    pub build: Option<crate::gamescope::Build>,
}

impl Default for GamescopeUi {
    fn default() -> Self {
        GamescopeUi {
            dep: Dependency::default(),
            build: crate::gamescope::build(),
        }
    }
}

impl GamescopeUi {
    /// Whether the installed AppImage is behind the pinned release.
    pub fn update_available(&self) -> bool {
        self.dep
            .installed
            .as_deref()
            .is_some_and(crate::gamescope::needs_update)
    }
}

impl App {
    /// Whether the pinned Gamescope AppImage is installed.
    pub fn gamescope_ready(&self) -> bool {
        self.pages.gamescope.dep.installed.is_some()
    }

    /// Re-read the installed revision and AppImage path. One marker read.
    pub fn refresh_gamescope(&mut self) {
        let Some(path) = crate::gamescope::installed(&self.env.dependencies) else {
            self.pages.gamescope.dep.installed = None;
            self.pages.gamescope.dep.path = None;
            return;
        };
        self.pages.gamescope.dep.installed = crate::gamescope::revision(&self.env.dependencies);
        self.pages.gamescope.dep.path = Some(path);
    }

    /// Download (or reinstall) the pinned gamescope AppImage.
    pub fn start_gamescope_install(&mut self) {
        if self.pages.gamescope.dep.downloading {
            return;
        }
        let Some(build) = self.pages.gamescope.build else {
            self.feed.status = t!("core_app_gamescope_001").to_string();
            return;
        };
        let proxy = self.config.settings.github_proxy.clone();
        self.pages.gamescope.dep.begin();
        self.feed.status =
            t!("core_app_gamescope_002", arg1 = crate::gamescope::VERSION).to_string();
        self.log(
            t!(
                "core_app_gamescope_003",
                arg1 = crate::gamescope::VERSION,
                arg2 = build.target.label()
            )
            .to_string(),
        );
        self.request(Effect::InstallGamescope { build, proxy });
    }

    /// Apply a report from the gamescope worker.
    pub fn handle_gamescope_event(&mut self, event: crate::gamescope::Event) {
        use crate::gamescope::Event;
        match event {
            Event::Log(line) => self.log(line),
            Event::Progress { done, total, speed } => {
                self.pages.gamescope.dep.progress = (done, total, speed);
                self.feed.status = t!(
                    "core_app_gamescope_004",
                    arg1 = self.pages.gamescope.dep.progress_text()
                )
                .to_string();
            }
            Event::Installed { version, path } => {
                self.pages
                    .gamescope
                    .dep
                    .mark_installed(version.clone(), path.clone());
                self.pages.gamescope.dep.message =
                    Some(t!("core_app_gamescope_005", version = version).to_string());
                self.feed.status = t!("core_app_gamescope_006", version = version).to_string();
                self.log(
                    t!(
                        "core_app_gamescope_009",
                        version = version,
                        arg1 = path.display()
                    )
                    .to_string(),
                );
            }
            Event::Failed(message) => {
                self.pages.gamescope.dep.mark_failed(message.clone());
                self.feed.status = t!("core_app_gamescope_007").to_string();
                self.log(t!("core_app_gamescope_008", message = message).to_string());
            }
        }
    }
}
