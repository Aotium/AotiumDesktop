//! The TinyRemapper card on the 依赖 page.
//!
//! One pinned jar, no picker: [`crate::tinyremapper`] says what it is, and the
//! button either downloads it or leaves it alone. Unlike aria2 this is required,
//! not optional — a version install cannot be remapped without it — so the
//! download page refuses to open until the jar is on disk.

use std::path::PathBuf;

use super::*;

/// What the TinyRemapper card shows.
#[derive(Debug, Clone)]
pub struct TinyRemapperUi {
    /// The version the installed jar's manifest reports, when it is on disk.
    pub installed: Option<String>,
    /// Where that jar is.
    pub path: Option<PathBuf>,
    /// Bytes done, bytes total, and the average speed.
    pub progress: (u64, u64, f64),
    /// A download is in flight.
    pub downloading: bool,
    /// The last download's result, for the card.
    pub message: Option<String>,
}

impl Default for TinyRemapperUi {
    fn default() -> Self {
        TinyRemapperUi {
            installed: None,
            path: None,
            progress: (0, 0, 0.0),
            downloading: false,
            message: None,
        }
    }
}

impl TinyRemapperUi {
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

    /// Whether the installed jar is behind the pinned release.
    pub fn update_available(&self) -> bool {
        self.installed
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
        self.tiny_remapper.path.is_some()
    }

    /// Re-read the installed jar's manifest. One zip open, nothing else.
    pub fn refresh_tiny_remapper(&mut self) {
        let Some(path) = crate::tinyremapper::installed(&self.dependencies) else {
            self.tiny_remapper.installed = None;
            self.tiny_remapper.path = None;
            return;
        };
        self.tiny_remapper.installed = crate::tinyremapper::probe(&path);
        // A file that is there but unreadable is still "not installed": the
        // remap would fail on it, so the page must offer to download it again.
        self.tiny_remapper.path = self.tiny_remapper.installed.is_some().then_some(path);
    }

    /// Download (or reinstall) the pinned TinyRemapper.
    pub fn start_tiny_remapper_install(&mut self) {
        if self.tiny_remapper.downloading {
            return;
        }
        self.tiny_remapper.downloading = true;
        self.tiny_remapper.progress = (0, 0, 0.0);
        self.tiny_remapper.message = None;
        self.status = format!("TinyRemapper {}：开始下载", crate::tinyremapper::VERSION);
        self.log(format!(
            "TinyRemapper {}（Fabric Maven）",
            crate::tinyremapper::VERSION
        ));
        self.request(Effect::InstallTinyRemapper);
    }

    /// Apply a report from the TinyRemapper worker.
    pub fn handle_tiny_remapper_event(&mut self, event: crate::tinyremapper::Event) {
        use crate::tinyremapper::Event;
        match event {
            Event::Log(line) => self.log(line),
            Event::Progress { done, total, speed } => {
                self.tiny_remapper.progress = (done, total, speed);
                self.status = format!("TinyRemapper：{}", self.tiny_remapper.progress_text());
            }
            Event::Installed { version, path } => {
                self.tiny_remapper.downloading = false;
                self.tiny_remapper.progress = (0, 0, 0.0);
                self.tiny_remapper.installed = Some(version.clone());
                self.tiny_remapper.path = Some(path.clone());
                self.tiny_remapper.message = Some(format!("TinyRemapper {version} 已安装"));
                self.status = format!("TinyRemapper {version} 已安装");
                self.log(format!("TinyRemapper {version} → {}", path.display()));
            }
            Event::Failed(message) => {
                self.tiny_remapper.downloading = false;
                self.tiny_remapper.progress = (0, 0, 0.0);
                self.tiny_remapper.message = Some(message.clone());
                self.status = "TinyRemapper 下载失败".to_string();
                self.log(format!("TinyRemapper 下载失败：{message}"));
            }
        }
    }
}
