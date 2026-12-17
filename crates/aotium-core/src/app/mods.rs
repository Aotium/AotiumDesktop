//! The Modrinth page: Fabric client mods for the selected instance.
//!
//! Phase 1 is a browser and installer, not a mod-profile manager. It searches
//! the public Modrinth index for the instance's exact Minecraft version, shows
//! the versions Modrinth marks as Fabric/client-compatible, and installs the
//! chosen jar plus its required Fabric dependencies into that instance's
//! `mods/`. Optional dependencies are reported but not installed; modpacks are
//! the other tab of the same page and every non-Fabric loader is out of scope.

use super::*;
use crate::modrinth;

/// Which half of the Modrinth page is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModrinthTab {
    /// Fabric client mods for one instance.
    #[default]
    Mods,
    /// Fabric modpacks, independent of any instance.
    Modpacks,
}

/// One Fabric instance that can receive a mod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FabricInstance {
    /// Directory name under `versions/`.
    pub dir: String,
    /// The vanilla version its mods must match.
    pub game_version: String,
}

impl FabricInstance {
    pub fn label(&self) -> String {
        t!(
            "core_app_mods_001",
            arg1 = self.dir,
            arg2 = self.game_version
        )
        .to_string()
    }
}

/// The Modrinth page's state.
#[derive(Debug, Clone, Default)]
pub struct ModsUi {
    /// Which half of the page is showing.
    pub tab: ModrinthTab,
    /// Every Fabric instance the mod picker can install into.
    pub instances: Vec<FabricInstance>,
    /// Selected row in [`ModsUi::instances`].
    pub instance_pick: usize,
    /// Instance directory under `versions/`, once a Fabric instance is selected.
    pub dir: Option<String>,
    /// The instance's vanilla version, used for every API query.
    pub game_version: String,
    /// The search results and the version list under them.
    pub list: ModrinthList,
    pub installing: bool,
    /// Jars the launcher owns in this instance, from the sidecar.
    pub installed: Vec<modrinth::TrackedMod>,
    /// A page-level explanation ("正在搜索…", "安装完成…").
    pub message: Option<String>,
}

impl ModsUi {
    /// The highlighted search result.
    pub fn selected_hit(&self) -> Option<&modrinth::SearchHit> {
        self.list.selected_hit()
    }

    /// The highlighted version of it.
    pub fn selected_version(&self) -> Option<&modrinth::Version> {
        self.list.selected_version()
    }

    pub fn has_fabric_target(&self) -> bool {
        self.dir.is_some()
    }
}

impl App {
    // ---- Modrinth page ----

    /// Open the Modrinth page for the instance selected on the home screen.
    ///
    /// The page follows the home selection: switching to another instance and
    /// coming back replaces the search context instead of installing into the
    /// previous instance behind the player's back.
    pub fn open_mods(&mut self) {
        if self.nav.screen == Screen::Login {
            self.close_login();
        }
        self.nav.screen = Screen::Mods;
        self.pages.mods.instances = self.fabric_instances();
        // Follow the home selection only when the current target is gone; the
        // page's own picker is what chooses an install destination afterwards.
        if !self.pages.mods.dir.as_deref().is_some_and(|dir| {
            self.pages
                .mods
                .instances
                .iter()
                .any(|entry| entry.dir == dir)
        }) {
            let home = self.selected_version().map(|version| version.dir.clone());
            self.pages.mods.instance_pick = self
                .pages
                .mods
                .instances
                .iter()
                .position(|entry| Some(&entry.dir) == home.as_ref())
                .unwrap_or(0);
            self.apply_mod_instance();
        } else {
            self.pages.mods.instance_pick = self
                .pages
                .mods
                .instances
                .iter()
                .position(|entry| Some(entry.dir.as_str()) == self.pages.mods.dir.as_deref())
                .unwrap_or(0);
            self.pages.mods.list.error = None;
            if let Some(dir) = self.pages.mods.dir.clone() {
                self.pages.mods.installed =
                    modrinth::installed(&self.env.root.join("versions").join(&dir));
            }
        }
        if self.pages.mods.tab == ModrinthTab::Modpacks {
            if self.pages.modpacks.list.hits.is_empty() && !self.pages.modpacks.list.searching {
                self.search_modpacks();
            }
        } else if self.pages.mods.dir.is_some() {
            if self.pages.mods.list.hits.is_empty() && !self.pages.mods.list.searching {
                self.search_mods();
            } else {
                self.feed.status =
                    t!("core_app_mods_002", arg1 = self.pages.mods.list.hits.len()).to_string();
            }
        }
    }

    /// Every installed Fabric instance, sorted by directory for a stable menu.
    fn fabric_instances(&self) -> Vec<FabricInstance> {
        let mut instances = self
            .library
            .all_versions
            .iter()
            .filter(|version| version.has_profile)
            .filter_map(|version| {
                let profile = crate::profile::read(&self.env.root, &version.dir);
                let marker = profile
                    .as_ref()
                    .and_then(|profile| profile.loader_id.as_deref());
                let fabric = marker.is_some_and(|id| id.eq_ignore_ascii_case("fabric"))
                    || version
                        .main_class
                        .as_deref()
                        .is_some_and(|class| class.to_ascii_lowercase().contains("fabricmc"));
                let game_version = crate::modpack::installed_metadata(
                    &self.env.root.join("versions").join(&version.dir),
                )
                .map(|metadata| metadata.minecraft)
                .filter(|minecraft| !minecraft.is_empty())
                .unwrap_or_else(|| version.base_version().to_string());
                fabric.then(|| FabricInstance {
                    dir: version.dir.clone(),
                    game_version,
                })
            })
            .collect::<Vec<_>>();
        instances.sort_by(|a, b| a.dir.cmp(&b.dir));
        instances
    }

    /// Switch the Modrinth page between mods and modpacks.
    pub fn set_modrinth_tab(&mut self, tab: ModrinthTab) {
        self.pages.mods.tab = tab;
        match tab {
            ModrinthTab::Mods => {
                if self.pages.mods.dir.is_some()
                    && self.pages.mods.list.hits.is_empty()
                    && !self.pages.mods.list.searching
                {
                    self.search_mods();
                }
            }
            ModrinthTab::Modpacks => {
                if self.pages.modpacks.list.hits.is_empty() && !self.pages.modpacks.list.searching {
                    self.search_modpacks();
                }
            }
        }
    }

    /// Choose the instance a mod is installed into.
    pub fn select_mod_instance(&mut self, index: usize) {
        if index >= self.pages.mods.instances.len() {
            return;
        }
        self.pages.mods.instance_pick = index;
        self.apply_mod_instance();
        self.search_mods();
    }

    fn apply_mod_instance(&mut self) {
        let Some(instance) = self
            .pages
            .mods
            .instances
            .get(self.pages.mods.instance_pick)
            .cloned()
        else {
            self.pages.mods.dir = None;
            self.pages.mods.game_version.clear();
            self.pages.mods.installed.clear();
            self.pages.mods.list.reset();
            self.pages.mods.list.error = Some(t!("core_app_mods_003").to_string());
            self.pages.mods.message = None;
            return;
        };
        let changed = self.pages.mods.dir.as_deref() != Some(instance.dir.as_str())
            || self.pages.mods.game_version != instance.game_version;
        self.pages.mods.dir = Some(instance.dir.clone());
        self.pages.mods.game_version = instance.game_version.clone();
        self.pages.mods.installed =
            modrinth::installed(&self.env.root.join("versions").join(&instance.dir));
        self.pages.mods.list.error = None;
        if changed {
            // A request for the previous instance may still be in flight. It
            // will be ignored by game_version, so let this target start a fresh
            // search instead of waiting on a flag nobody will clear.
            self.pages.mods.list.reset();
            self.pages.mods.message = None;
            self.log(
                t!(
                    "core_app_mods_004",
                    arg1 = instance.dir,
                    arg2 = instance.game_version
                )
                .to_string(),
            );
        }
    }

    /// Update the search box without touching the network; the search button
    /// calls [`App::search_mods`].
    pub fn set_mods_query(&mut self, query: &str) {
        self.pages.mods.list.query = query.to_string();
    }

    /// Ask Modrinth for Fabric mods for this instance's game version.
    pub fn search_mods(&mut self) {
        if self.pages.mods.dir.is_none() || self.pages.mods.list.searching {
            return;
        }
        self.pages.mods.list.begin_search();
        let query = self.pages.mods.list.query.clone();
        self.feed.status = if query.trim().is_empty() {
            t!("core_app_mods_005").to_string()
        } else {
            t!("core_app_mods_006", query = query).to_string()
        };
        self.request(Effect::SearchMods {
            game_version: self.pages.mods.game_version.clone(),
            query,
        });
    }

    /// Select a search result and immediately ask for its compatible versions.
    pub fn select_mods_hit(&mut self, index: usize) {
        let Some(project_id) = self.pages.mods.list.select_hit(index) else {
            return;
        };
        self.load_mod_versions(project_id);
    }

    fn load_mod_versions(&mut self, project_id: String) {
        if self.pages.mods.dir.is_none() || !self.pages.mods.list.begin_versions(&project_id) {
            return;
        }
        self.feed.status = t!("core_app_mods_007").to_string();
        self.request(Effect::FetchModVersions {
            project_id,
            game_version: self.pages.mods.game_version.clone(),
        });
    }

    /// Choose one version from the selected project's list.
    pub fn select_mod_version(&mut self, index: usize) {
        self.pages.mods.list.select_version(index);
    }

    /// Install the version under the cursor, resolving required dependencies.
    pub fn install_selected_mod(&mut self) {
        if self.pages.mods.installing {
            self.feed.status = t!("core_app_mods_008").to_string();
            return;
        }
        let Some(dir) = self.pages.mods.dir.clone() else {
            return;
        };
        let Some(version) = self.pages.mods.selected_version().cloned() else {
            self.feed.status = t!("core_app_mods_009").to_string();
            return;
        };
        if version.primary_file().is_none() {
            self.feed.status = t!("core_app_mods_010").to_string();
            return;
        }
        let title = self
            .pages
            .mods
            .selected_hit()
            .filter(|hit| hit.project_id == version.project_id)
            .map(|hit| hit.title.clone())
            .unwrap_or_else(|| version.name.clone());
        self.pages.mods.installing = true;
        self.pages.mods.list.error = None;
        self.pages.mods.message = Some(
            t!(
                "core_app_mods_011",
                title = title,
                arg1 = version.version_number
            )
            .to_string(),
        );
        self.feed.status = t!(
            "core_app_mods_012",
            title = title,
            arg1 = version.version_number
        )
        .to_string();
        self.log(
            t!(
                "core_app_mods_013",
                title = title,
                arg1 = version.version_number,
                arg2 = self.pages.mods.game_version
            )
            .to_string(),
        );
        self.request(Effect::InstallMod {
            version_dir: self.env.root.join("versions").join(&dir),
            game_version: self.pages.mods.game_version.clone(),
            version: Box::new(version),
            title,
        });
    }

    /// Remove a jar this launcher installed. Untracked files are never touched.
    pub fn remove_mod(&mut self, filename: &str) {
        if self.pages.mods.installing {
            self.feed.status = t!("core_app_mods_014").to_string();
            return;
        }
        let Some(dir) = self.pages.mods.dir.clone() else {
            return;
        };
        if !self
            .pages
            .mods
            .installed
            .iter()
            .any(|entry| entry.filename == filename)
        {
            return;
        }
        self.log(t!("core_app_mods_015", filename = filename).to_string());
        self.request(Effect::RemoveMod {
            version_dir: self.env.root.join("versions").join(&dir),
            filename: filename.to_string(),
        });
    }

    // ---- worker reports ----

    pub fn handle_mod_search_event(&mut self, event: modrinth::SearchEvent) {
        match event {
            modrinth::SearchEvent::Loaded { game_version, hits } => {
                if game_version != self.pages.mods.game_version {
                    return;
                }
                self.pages.mods.list.finish_search(hits);
                let found = self.pages.mods.list.hits.len();
                self.pages.mods.message = Some(t!("core_app_mods_016", found = found).to_string());
                self.feed.status = t!("core_app_mods_017", found = found).to_string();
                self.log(t!("core_app_mods_018", found = found).to_string());
                if let Some(project) = self
                    .pages
                    .mods
                    .list
                    .hits
                    .first()
                    .map(|hit| hit.project_id.clone())
                {
                    self.load_mod_versions(project);
                }
            }
            modrinth::SearchEvent::Failed(message) => {
                self.pages.mods.list.fail_search(message.clone());
                self.pages.mods.message = Some(t!("core_app_mods_019").to_string());
                self.feed.status = t!("core_app_mods_020", message = message).to_string();
                self.log(t!("core_app_mods_021", message = message).to_string());
            }
        }
    }

    pub fn handle_mod_versions_event(&mut self, event: modrinth::VersionsEvent) {
        match event {
            modrinth::VersionsEvent::Loaded {
                project_id,
                game_version,
                versions,
            } => {
                if self.pages.mods.list.versions_for.as_deref() != Some(project_id.as_str())
                    || game_version != self.pages.mods.game_version
                {
                    return;
                }
                self.pages.mods.list.finish_versions(versions);
                self.pages.mods.message = Some(if self.pages.mods.list.versions.is_empty() {
                    t!("core_app_mods_022").to_string()
                } else {
                    t!(
                        "core_app_mods_023",
                        arg1 = self.pages.mods.list.versions.len()
                    )
                    .to_string()
                });
                self.feed.status = self.pages.mods.message.clone().unwrap_or_default();
            }
            modrinth::VersionsEvent::Failed(message) => {
                self.pages.mods.list.fail_versions(message.clone());
                self.pages.mods.message = Some(t!("core_app_mods_024").to_string());
                self.feed.status = t!("core_app_mods_025", message = message).to_string();
                self.log(t!("core_app_mods_026", message = message).to_string());
            }
        }
    }

    pub fn handle_mod_install_event(&mut self, event: modrinth::InstallEvent) {
        match event {
            modrinth::InstallEvent::Log(line) => {
                self.feed.status = line.clone();
                self.log(line);
            }
            modrinth::InstallEvent::Installed(entry) => {
                if let Some(existing) = self
                    .pages
                    .mods
                    .installed
                    .iter_mut()
                    .find(|mod_entry| mod_entry.project_id == entry.project_id)
                {
                    *existing = entry;
                } else {
                    self.pages.mods.installed.push(entry);
                }
            }
            modrinth::InstallEvent::Finished { installed, skipped } => {
                self.pages.mods.installing = false;
                self.pages.mods.installed = self
                    .pages
                    .mods
                    .dir
                    .as_ref()
                    .map(|dir| modrinth::installed(&self.env.root.join("versions").join(dir)))
                    .unwrap_or_default();
                self.pages.mods.message = Some(if installed == 0 {
                    t!("core_app_mods_027", skipped = skipped).to_string()
                } else {
                    t!(
                        "core_app_mods_028",
                        installed = installed,
                        skipped = skipped
                    )
                    .to_string()
                });
                self.feed.status = self.pages.mods.message.clone().unwrap_or_default();
                self.log(self.feed.status.clone());
            }
            modrinth::InstallEvent::Failed(message) => {
                self.pages.mods.installing = false;
                self.pages.mods.list.error = Some(message.clone());
                self.pages.mods.message = Some(t!("core_app_mods_029").to_string());
                self.feed.status = t!("core_app_mods_030").to_string();
                self.log(t!("core_app_mods_031", message = message).to_string());
            }
        }
    }

    pub fn handle_mod_remove_event(&mut self, event: modrinth::RemoveEvent) {
        match event {
            modrinth::RemoveEvent::Removed { filename } => {
                self.pages
                    .mods
                    .installed
                    .retain(|entry| entry.filename != filename);
                self.feed.status = t!("core_app_mods_032", filename = filename).to_string();
                self.log(self.feed.status.clone());
            }
            modrinth::RemoveEvent::Failed(message) => {
                self.pages.mods.list.error = Some(message.clone());
                self.feed.status = t!("core_app_mods_033").to_string();
                self.log(t!("core_app_mods_034", message = message).to_string());
            }
        }
    }
}
