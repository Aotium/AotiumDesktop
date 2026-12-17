//! The TinyRemapper card on the 依赖 page.
//!
//! One pinned jar, no picker: [`crate::tinyremapper`] says what it is, and the
//! button either downloads it or leaves it alone. Unlike aria2 this is required,
//! not optional — a version install cannot be remapped without it — so the
//! download page refuses to open until the jar is on disk.

use super::*;

/// What the TinyRemapper card shows.
///
/// Everything on it is the shared [`Dependency`] half; the card has no state of
/// its own.
#[derive(Debug, Clone, Default)]
pub struct TinyRemapperUi {
    pub dep: Dependency,
}

impl TinyRemapperUi {
    /// Whether the installed jar is behind the pinned release.
    pub fn update_available(&self) -> bool {
        self.dep
            .installed
            .as_deref()
            .is_some_and(crate::tinyremapper::needs_update)
    }
}

impl App {
    /// Whether the remapping tool is on disk.
    ///
    /// Every version install is remapped, so this is part of what decides
    /// whether the download page has anything to offer.
    /// [`Self::refresh_tiny_remapper`] owns the answer: it reads the jar's
    /// manifest at startup and after the card installs a new build, so this
    /// never touches the disk twice.
    pub fn tiny_remapper_ready(&self) -> bool {
        self.pages.tiny_remapper.dep.path.is_some()
    }

    /// Re-read the installed jar's manifest. One zip open, nothing else.
    pub fn refresh_tiny_remapper(&mut self) {
        let Some(path) = crate::tinyremapper::installed(&self.env.dependencies) else {
            self.pages.tiny_remapper.dep.installed = None;
            self.pages.tiny_remapper.dep.path = None;
            return;
        };
        self.pages.tiny_remapper.dep.installed = crate::tinyremapper::probe(&path);
        // A file that is there but unreadable is still "not installed": the
        // remap would fail on it, so the page must offer to download it again.
        self.pages.tiny_remapper.dep.path = self
            .pages
            .tiny_remapper
            .dep
            .installed
            .is_some()
            .then_some(path);
    }

    /// Download (or reinstall) the pinned TinyRemapper.
    pub fn start_tiny_remapper_install(&mut self) {
        if self.pages.tiny_remapper.dep.downloading {
            return;
        }
        self.pages.tiny_remapper.dep.begin();
        self.feed.status = t!(
            "core_app_tinyremapper_001",
            arg1 = crate::tinyremapper::VERSION
        )
        .to_string();
        self.log(
            t!(
                "core_app_tinyremapper_002",
                arg1 = crate::tinyremapper::VERSION
            )
            .to_string(),
        );
        self.request(Effect::InstallTinyRemapper);
    }

    /// Apply a report from the TinyRemapper worker.
    pub fn handle_tiny_remapper_event(&mut self, event: crate::tinyremapper::Event) {
        use crate::tinyremapper::Event;
        match event {
            Event::Log(line) => self.log(line),
            Event::Progress { done, total, speed } => {
                self.pages.tiny_remapper.dep.progress = (done, total, speed);
                self.feed.status = t!(
                    "core_app_tinyremapper_003",
                    arg1 = self.pages.tiny_remapper.dep.progress_text()
                )
                .to_string();
            }
            Event::Installed { version, path } => {
                self.pages
                    .tiny_remapper
                    .dep
                    .mark_installed(version.clone(), path.clone());
                self.pages.tiny_remapper.dep.message =
                    Some(t!("core_app_tinyremapper_004", version = version).to_string());
                self.feed.status = t!("core_app_tinyremapper_005", version = version).to_string();
                self.log(
                    t!(
                        "core_app_tinyremapper_008",
                        version = version,
                        arg1 = path.display()
                    )
                    .to_string(),
                );
            }
            Event::Failed(message) => {
                self.pages.tiny_remapper.dep.mark_failed(message.clone());
                self.feed.status = t!("core_app_tinyremapper_006").to_string();
                self.log(t!("core_app_tinyremapper_007", message = message).to_string());
            }
        }
    }
}
