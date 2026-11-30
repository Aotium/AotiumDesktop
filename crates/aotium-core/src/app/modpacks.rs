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
    pub query: String,
    pub hits: Vec<modrinth::SearchHit>,
    pub selected: usize,
    pub versions: Vec<modrinth::Version>,
    pub versions_for: Option<String>,
    pub version_pick: usize,
    pub searching: bool,
    pub loading_versions: bool,
    pub installing: bool,
    pub message: Option<String>,
    pub error: Option<String>,
}

impl ModpacksUi {
    pub fn selected_hit(&self) -> Option<&modrinth::SearchHit> {
        self.hits.get(self.selected)
    }

    pub fn selected_version(&self) -> Option<&modrinth::Version> {
        self.versions.get(self.version_pick)
    }
}

impl App {
    /// Open the Modrinth modpack page. No instance has to be selected: the pack
    /// brings its own Minecraft and Fabric versions.
    pub fn open_modpacks(&mut self) {
        if self.screen == Screen::Login {
            self.close_login();
        }
        self.screen = Screen::Modpacks;
        if self.modpacks.hits.is_empty() && !self.modpacks.searching {
            self.search_modpacks();
        } else {
            self.status = format!("整合包：{} 个结果", self.modpacks.hits.len());
        }
    }

    pub fn set_modpacks_query(&mut self, query: &str) {
        self.modpacks.query = query.to_string();
    }

    pub fn search_modpacks(&mut self) {
        if self.modpacks.searching {
            return;
        }
        self.modpacks.searching = true;
        self.modpacks.error = None;
        self.modpacks.versions.clear();
        self.modpacks.versions_for = None;
        self.modpacks.version_pick = 0;
        let query = self.modpacks.query.clone();
        self.status = if query.trim().is_empty() {
            "整合包：正在获取热门 Fabric 整合包".to_string()
        } else {
            format!("整合包：正在搜索「{query}」")
        };
        self.request(Effect::SearchModpacks { query });
    }

    pub fn select_modpack_hit(&mut self, index: usize) {
        let Some(hit) = self.modpacks.hits.get(index).cloned() else {
            return;
        };
        self.modpacks.selected = index;
        self.load_modpack_versions(hit.project_id);
    }

    fn load_modpack_versions(&mut self, project_id: String) {
        if self.modpacks.loading_versions
            && self.modpacks.versions_for.as_deref() == Some(&project_id)
        {
            return;
        }
        self.modpacks.versions.clear();
        self.modpacks.version_pick = 0;
        self.modpacks.versions_for = Some(project_id.clone());
        self.modpacks.loading_versions = true;
        self.modpacks.error = None;
        self.status = "整合包：正在读取版本".to_string();
        self.request(Effect::FetchModpackVersions { project_id });
    }

    pub fn select_modpack_version(&mut self, index: usize) {
        if index < self.modpacks.versions.len() {
            self.modpacks.version_pick = index;
        }
    }

    /// Install the version under the cursor. The pack's own Minecraft and Fabric
    /// versions are read from its `.mrpack`; no instance needs to be selected.
    pub fn install_selected_modpack(&mut self) {
        if self.install_running || self.modpacks.installing {
            self.status = "已有下载任务正在进行".to_string();
            self.log(self.status.clone());
            return;
        }
        if let Some(reason) = self.download_blocked() {
            self.modpacks.error = Some(reason.clone());
            self.status = reason.clone();
            self.log(reason);
            return;
        }
        let Some(version) = self.modpacks.selected_version().cloned() else {
            self.status = "整合包：先选择一个可安装版本".to_string();
            return;
        };
        if version.pack_file().is_none() {
            self.status = "整合包：这个版本没有 .mrpack 文件".to_string();
            return;
        }
        let title = self
            .modpacks
            .selected_hit()
            .filter(|hit| hit.project_id == version.project_id)
            .map(|hit| hit.title.clone())
            .unwrap_or_else(|| version.name.clone());
        self.modpacks.installing = true;
        self.modpacks.error = None;
        self.modpacks.message = Some(format!("正在安装 {title} {}…", version.version_number));
        self.begin_pack_install();
        self.log(format!(
            "安装整合包 {title} {}（仅 Fabric）",
            version.version_number
        ));
        self.request(Effect::InstallModpack {
            version: Box::new(version),
            title,
        });
    }

    /// Import a local `.mrpack` chosen from the File menu.
    pub fn import_modpack(&mut self, path: PathBuf) {
        if self.install_running || self.modpacks.installing {
            self.status = "已有下载任务正在进行".to_string();
            self.log(self.status.clone());
            return;
        }
        if let Some(reason) = self.download_blocked() {
            self.status = reason.clone();
            self.log(reason);
            return;
        }
        self.modpacks.installing = true;
        self.modpacks.error = None;
        self.modpacks.message = Some("正在导入整合包…".to_string());
        self.begin_pack_install();
        self.log(format!("导入整合包 {}", path.display()));
        self.request(Effect::ImportModpack { path });
    }

    /// Export the selected instance as a `.mrpack` to `path`.
    pub fn export_modpack(&mut self, path: PathBuf) {
        let Some(version) = self.selected_version().cloned() else {
            self.status = "没有选中的版本".to_string();
            self.log(self.status.clone());
            return;
        };
        self.status = format!("正在导出 {} 为整合包…", version.dir);
        self.log(format!("导出整合包：{}", version.dir));
        self.request(Effect::ExportModpack {
            dir: version.dir,
            path,
        });
    }

    fn begin_pack_install(&mut self) {
        self.install_running = true;
        self.download.stage = DownloadStage::Installing;
        self.download.installed = None;
        self.download.summary = None;
        self.download.repairing = None;
        self.download.repair = None;
        self.download.started = Some(Instant::now());
        self.download.error = None;
        self.screen = Screen::Download;
        self.status = "整合包：准备下载…".to_string();
    }

    pub fn handle_pack_search_event(&mut self, event: modrinth::PackSearchEvent) {
        self.modpacks.searching = false;
        match event {
            modrinth::PackSearchEvent::Loaded(hits) => {
                self.modpacks.error = None;
                self.modpacks.hits = hits;
                self.modpacks.selected = 0;
                self.modpacks.versions.clear();
                self.modpacks.versions_for = None;
                self.status = format!("整合包：{} 个 Fabric 整合包", self.modpacks.hits.len());
                self.log(self.status.clone());
                if let Some(hit) = self.modpacks.hits.first().cloned() {
                    self.load_modpack_versions(hit.project_id);
                }
            }
            modrinth::PackSearchEvent::Failed(reason) => {
                self.modpacks.error = Some(reason.clone());
                self.status = "整合包搜索失败".to_string();
                self.log(format!("整合包搜索失败：{reason}"));
            }
        }
    }

    pub fn handle_pack_versions_event(&mut self, event: modrinth::PackVersionsEvent) {
        self.modpacks.loading_versions = false;
        match event {
            modrinth::PackVersionsEvent::Loaded {
                project_id,
                versions,
            } => {
                if self.modpacks.versions_for.as_deref() != Some(&project_id) {
                    return;
                }
                self.modpacks.error = None;
                self.modpacks.versions = versions;
                self.modpacks.version_pick = 0;
                self.status = format!("整合包：{} 个可安装版本", self.modpacks.versions.len());
            }
            modrinth::PackVersionsEvent::Failed(reason) => {
                self.modpacks.error = Some(reason.clone());
                self.status = "整合包版本读取失败".to_string();
                self.log(format!("整合包版本读取失败：{reason}"));
            }
        }
    }

    pub fn handle_pack_install_event(&mut self, event: InstallEvent) {
        if matches!(
            event,
            InstallEvent::Finished { .. } | InstallEvent::Failed(_)
        ) {
            self.modpacks.installing = false;
            if matches!(event, InstallEvent::Finished { .. }) {
                self.modpacks.message = Some("整合包安装完成".to_string());
            }
        }
        self.handle_install_event(event);
    }

    pub fn handle_modpack_export_event(&mut self, event: crate::modpack::ExportEvent) {
        match event {
            crate::modpack::ExportEvent::Finished { path, files } => {
                self.status = "整合包已导出".to_string();
                self.log(format!("已导出整合包 {}（{files} 个文件）", path.display()));
            }
            crate::modpack::ExportEvent::Failed(reason) => {
                self.status = "整合包导出失败".to_string();
                self.log(format!("无法导出整合包：{reason}"));
            }
        }
    }
}
