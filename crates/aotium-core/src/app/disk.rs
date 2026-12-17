//! The settings page's disk-cleaning actions.
//!
//! Both buttons hand a long disk walk to a worker; the state machine only
//! records which button is in flight so a second click cannot start a second
//! sweep over the same tree.

use super::*;

/// The disk-cleaning block's state.
#[derive(Debug, Clone, Default)]
pub struct DiskUi {
    /// True while a language sweep or cache clear is running.
    pub busy: bool,
    /// Result of the last run, shown under the buttons.
    pub note: String,
}

impl App {
    /// Delete language objects no installed instance currently selects.
    pub fn clean_language_files(&mut self) {
        if self.pages.disk.busy {
            self.feed.status = t!("core_app_disk_001").to_string();
            return;
        }
        self.pages.disk.busy = true;
        self.pages.disk.note.clear();
        self.feed.status = t!("core_app_disk_002").to_string();
        self.log(t!("core_app_disk_003").to_string());
        let installed = self
            .library
            .all_versions
            .iter()
            .map(|version| version.dir.clone())
            .collect();
        self.request(Effect::CleanLanguages(installed));
    }

    /// Delete logs and crash reports everywhere under `data/`.
    pub fn clear_logs(&mut self) {
        if self.pages.disk.busy {
            self.feed.status = t!("core_app_disk_004").to_string();
            return;
        }
        self.pages.disk.busy = true;
        self.pages.disk.note.clear();
        self.feed.status = t!("core_app_disk_005").to_string();
        self.log(t!("core_app_disk_006").to_string());
        self.request(Effect::ClearLogs);
    }

    /// Empty `data/cache`; the next install recreates what it needs.
    pub fn clear_download_cache(&mut self) {
        if self.pages.disk.busy {
            self.feed.status = t!("core_app_disk_007").to_string();
            return;
        }
        self.pages.disk.busy = true;
        self.pages.disk.note.clear();
        self.feed.status = t!("core_app_disk_008").to_string();
        self.log(t!("core_app_disk_009").to_string());
        self.request(Effect::ClearCache);
    }

    /// Apply the result of either button.
    pub fn handle_disk_report(&mut self, report: cleanup::DiskReport) {
        let note = report.note();
        self.pages.disk.busy = false;
        self.pages.disk.note = note.clone();
        self.feed.status = note.clone();
        self.log(t!("core_app_disk_010", note = note).to_string());
    }
}
