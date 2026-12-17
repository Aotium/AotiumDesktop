//! Modrinth modpacks: Fabric-only search, version pick and install.
//!
//! A pack install starts from the download page's progress state because it is
//! the same aria2 run as a normal install. Importing a local `.mrpack` and
//! exporting the selected instance live under the File menu; both report
//! through the same task machinery as everything else.

use super::*;
use crate::modrinth;

/// The Modrinth modpack page's state.
#[derive(Debug, Clone, Default)]
pub struct ModpacksUi {
    /// The search results and the version list under them.
    pub list: ModrinthList,
    pub installing: bool,
    pub message: Option<String>,
}

impl ModpacksUi {
    /// The highlighted search result.
    pub fn selected_hit(&self) -> Option<&modrinth::SearchHit> {
        self.list.selected_hit()
    }

    /// The highlighted version of it.
    pub fn selected_version(&self) -> Option<&modrinth::Version> {
        self.list.selected_version()
    }
}

impl App {
    pub fn set_modpacks_query(&mut self, query: &str) {
        self.pages.modpacks.list.query = query.to_string();
    }

    pub fn search_modpacks(&mut self) {
        if self.pages.modpacks.list.searching {
            return;
        }
        self.pages.modpacks.list.begin_search();
        let query = self.pages.modpacks.list.query.clone();
        self.feed.status = if query.trim().is_empty() {
            t!("core_app_modpacks_001").to_string()
        } else {
            t!("core_app_modpacks_002", query = query).to_string()
        };
        self.request(Effect::SearchModpacks { query });
    }

    pub fn select_modpack_hit(&mut self, index: usize) {
        let Some(project_id) = self.pages.modpacks.list.select_hit(index) else {
            return;
        };
        self.load_modpack_versions(project_id);
    }

    fn load_modpack_versions(&mut self, project_id: String) {
        if !self.pages.modpacks.list.begin_versions(&project_id) {
            return;
        }
        self.feed.status = t!("core_app_modpacks_003").to_string();
        self.request(Effect::FetchModpackVersions { project_id });
    }

    pub fn select_modpack_version(&mut self, index: usize) {
        self.pages.modpacks.list.select_version(index);
    }

    /// Install the version under the cursor. The pack's own Minecraft and Fabric
    /// versions are read from its `.mrpack`; no instance needs to be selected.
    pub fn install_selected_modpack(&mut self) {
        if self.machine.install_running || self.pages.modpacks.installing {
            self.feed.status = t!("core_app_modpacks_004").to_string();
            self.log(self.feed.status.clone());
            return;
        }
        if let Some(blocked) = self.download_blocked() {
            self.pages.modpacks.list.error = Some(blocked.reason.clone());
            self.feed.status = blocked.reason.clone();
            self.log(blocked.reason);
            return;
        }
        let Some(version) = self.pages.modpacks.list.selected_version().cloned() else {
            self.feed.status = t!("core_app_modpacks_005").to_string();
            return;
        };
        if version.pack_file().is_none() {
            self.feed.status = t!("core_app_modpacks_006").to_string();
            return;
        }
        let title = self
            .pages
            .modpacks
            .selected_hit()
            .filter(|hit| hit.project_id == version.project_id)
            .map(|hit| hit.title.clone())
            .unwrap_or_else(|| version.name.clone());
        self.pages.modpacks.installing = true;
        self.pages.modpacks.list.error = None;
        self.pages.modpacks.message = Some(
            t!(
                "core_app_modpacks_007",
                title = title,
                arg1 = version.version_number
            )
            .to_string(),
        );
        self.begin_pack_install();
        self.log(
            t!(
                "core_app_modpacks_008",
                title = title,
                arg1 = version.version_number
            )
            .to_string(),
        );
        self.request(Effect::InstallModpack {
            version: Box::new(version),
            title,
        });
    }

    /// Import a local `.mrpack` chosen from the File menu.
    pub fn import_modpack(&mut self, path: PathBuf) {
        if self.machine.install_running || self.pages.modpacks.installing {
            self.feed.status = t!("core_app_modpacks_009").to_string();
            self.log(self.feed.status.clone());
            return;
        }
        if let Some(blocked) = self.download_blocked() {
            self.feed.status = blocked.reason.clone();
            self.log(blocked.reason);
            return;
        }
        self.pages.modpacks.installing = true;
        self.pages.modpacks.list.error = None;
        self.pages.modpacks.message = Some(t!("core_app_modpacks_010").to_string());
        self.begin_pack_install();
        self.log(t!("core_app_modpacks_011", arg1 = path.display()).to_string());
        self.request(Effect::ImportModpack { path });
    }

    /// Export the selected instance as a `.mrpack` to `path`.
    pub fn export_modpack(&mut self, path: PathBuf) {
        let Some(version) = self.selected_version().cloned() else {
            self.feed.status = t!("core_app_modpacks_012").to_string();
            self.log(self.feed.status.clone());
            return;
        };
        self.feed.status = t!("core_app_modpacks_013", arg1 = version.dir).to_string();
        self.log(t!("core_app_modpacks_014", arg1 = version.dir).to_string());
        self.request(Effect::ExportModpack {
            dir: version.dir,
            path,
        });
    }

    fn begin_pack_install(&mut self) {
        self.machine.install_running = true;
        self.pages.download.stage = DownloadStage::Installing;
        self.pages.download.installed = None;
        self.pages.download.summary = None;
        self.pages.download.repairing = None;
        self.pages.download.repair = None;
        self.pages.download.started = Some(Instant::now());
        self.pages.download.error = None;
        self.nav.screen = Screen::Download;
        self.feed.status = t!("core_app_modpacks_015").to_string();
    }

    pub fn handle_pack_search_event(&mut self, event: modrinth::PackSearchEvent) {
        match event {
            modrinth::PackSearchEvent::Loaded(hits) => {
                self.pages.modpacks.list.finish_search(hits);
                let found = self.pages.modpacks.list.hits.len();
                self.feed.status = t!("core_app_modpacks_016", found = found).to_string();
                self.log(self.feed.status.clone());
                if let Some(hit) = self.pages.modpacks.list.hits.first().cloned() {
                    self.load_modpack_versions(hit.project_id);
                }
            }
            modrinth::PackSearchEvent::Failed(reason) => {
                self.pages.modpacks.list.fail_search(reason.clone());
                self.feed.status = t!("core_app_modpacks_017").to_string();
                self.log(t!("core_app_modpacks_018", reason = reason).to_string());
            }
        }
    }

    pub fn handle_pack_versions_event(&mut self, event: modrinth::PackVersionsEvent) {
        match event {
            modrinth::PackVersionsEvent::Loaded {
                project_id,
                versions,
            } => {
                if self.pages.modpacks.list.versions_for.as_deref() != Some(&project_id) {
                    self.pages.modpacks.list.loading_versions = false;
                    return;
                }
                self.pages.modpacks.list.finish_versions(versions);
                self.feed.status = t!(
                    "core_app_modpacks_019",
                    arg1 = self.pages.modpacks.list.versions.len()
                )
                .to_string();
            }
            modrinth::PackVersionsEvent::Failed(reason) => {
                self.pages.modpacks.list.fail_versions(reason.clone());
                self.feed.status = t!("core_app_modpacks_020").to_string();
                self.log(t!("core_app_modpacks_021", reason = reason).to_string());
            }
        }
    }

    pub fn handle_pack_install_event(&mut self, event: InstallEvent) {
        if matches!(
            event,
            InstallEvent::Finished { .. } | InstallEvent::Failed(_)
        ) {
            self.pages.modpacks.installing = false;
            if matches!(event, InstallEvent::Finished { .. }) {
                self.pages.modpacks.message = Some(t!("core_app_modpacks_022").to_string());
            }
        }
        self.handle_install_event(event);
    }

    pub fn handle_modpack_export_event(&mut self, event: crate::modpack::ExportEvent) {
        match event {
            crate::modpack::ExportEvent::Finished { path, files } => {
                self.feed.status = t!("core_app_modpacks_023").to_string();
                self.log(
                    t!(
                        "core_app_modpacks_024",
                        arg1 = path.display(),
                        files = files
                    )
                    .to_string(),
                );
            }
            crate::modpack::ExportEvent::Failed(reason) => {
                self.feed.status = t!("core_app_modpacks_025").to_string();
                self.log(t!("core_app_modpacks_026", reason = reason).to_string());
            }
        }
    }
}
