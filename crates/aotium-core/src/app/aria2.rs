//! The aria2 card on the 依赖 page.
//!
//! One pinned binary, no version picker: the table in [`crate::aria2`] says what
//! this machine gets, and the button either downloads it or leaves it alone.
//! aria2 is optional — nothing in the launch path needs it — so a platform
//! without a pinned build simply shows no build instead of failing.

use std::path::PathBuf;

use super::*;

/// What the aria2 card shows.
///
/// Everything but the pinned build is the shared [`Dependency`] half.
#[derive(Debug, Clone)]
pub struct Aria2Ui {
    pub dep: Dependency,
    /// The pinned build for this machine, if there is one.
    pub build: Option<crate::aria2::Build>,
}

impl Default for Aria2Ui {
    fn default() -> Self {
        Aria2Ui {
            dep: Dependency::default(),
            build: crate::aria2::build(),
        }
    }
}

impl Aria2Ui {
    /// Whether the installed binary is behind the pinned build.
    pub fn update_available(&self) -> bool {
        self.dep
            .installed
            .as_deref()
            .is_some_and(crate::aria2::needs_update)
    }
}

impl App {
    /// Where the helper programs live.
    ///
    /// Every card on the dependency page is re-read from that directory: the
    /// main loop calls this once at startup, after `data/dependencies` is known.
    pub fn set_dependencies(&mut self, dependencies: PathBuf) {
        self.env.dependencies = dependencies;
        self.refresh_aria2();
        #[cfg(target_os = "linux")]
        self.refresh_gamescope();
        self.refresh_tiny_remapper();
        self.refresh_arthas();
    }

    /// Whether the download engine is on disk.
    ///
    /// Both the install and the repair worker move every byte through
    /// `aria2c`, so this is what decides whether the download page has anything
    /// to offer. [`Self::refresh_aria2`] owns the answer: it probes at startup and
    /// after the card installs a new build, so this never touches the disk twice.
    pub fn aria2_ready(&self) -> bool {
        self.pages.aria2.dep.path.is_some()
    }

    /// Re-probe the installed binary. One `--version` run, nothing else.
    pub fn refresh_aria2(&mut self) {
        let Some(path) = crate::aria2::installed(&self.env.dependencies) else {
            self.pages.aria2.dep.installed = None;
            self.pages.aria2.dep.path = None;
            return;
        };
        self.pages.aria2.dep.installed = crate::aria2::probe(&path);
        self.pages.aria2.dep.path = Some(path);
    }

    /// Download (or reinstall) the pinned aria2.
    pub fn start_aria2_install(&mut self) {
        if self.pages.aria2.dep.downloading {
            return;
        }
        let Some(build) = self.pages.aria2.build else {
            self.feed.status = t!("core_app_aria2_001").to_string();
            return;
        };
        let proxy = self.config.settings.github_proxy.clone();
        self.pages.aria2.dep.begin();
        self.feed.status = t!("core_app_aria2_002", arg1 = crate::aria2::VERSION).to_string();
        self.log(
            t!(
                "core_app_aria2_003",
                arg1 = crate::aria2::VERSION,
                arg2 = build.target.label()
            )
            .to_string(),
        );
        self.request(Effect::InstallAria2 { build, proxy });
    }

    /// Apply a report from the aria2 worker.
    pub fn handle_aria2_event(&mut self, event: crate::aria2::Event) {
        use crate::aria2::Event;
        match event {
            Event::Log(line) => self.log(line),
            Event::Progress { done, total, speed } => {
                self.pages.aria2.dep.progress = (done, total, speed);
                self.feed.status = t!(
                    "core_app_aria2_004",
                    arg1 = self.pages.aria2.dep.progress_text()
                )
                .to_string();
            }
            Event::Installed { version, path } => {
                self.pages
                    .aria2
                    .dep
                    .mark_installed(version.clone(), path.clone());
                self.pages.aria2.dep.message =
                    Some(t!("core_app_aria2_005", version = version).to_string());
                self.feed.status = t!("core_app_aria2_006", version = version).to_string();
                self.log(
                    t!(
                        "core_app_aria2_009",
                        version = version,
                        arg1 = path.display()
                    )
                    .to_string(),
                );
            }
            Event::Failed(message) => {
                self.pages.aria2.dep.mark_failed(message.clone());
                self.feed.status = t!("core_app_aria2_007").to_string();
                self.log(t!("core_app_aria2_008", message = message).to_string());
            }
        }
    }
}
