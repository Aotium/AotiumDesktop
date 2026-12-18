use super::*;

impl App {
    // ---- uninstalling ----

    /// What a confirmation dialog needs: the version, what depends on it, and
    /// how much disk it occupies.
    pub fn uninstall_plan(&mut self) -> Option<(String, Vec<String>, Option<u64>)> {
        // Only a pending question has a plan: without this the dialog renders on
        // every frame in which some version happens to be selected.
        self.machine.uninstall_confirm.as_ref()?;
        let version = self.selected_version()?.clone();
        // Whatever the front-end last measured; `None` while it is still walking.
        let size = self.selected_size();
        let dependents = self.dependents_of(&version);
        Some((version.dir, dependents, size))
    }

    /// Whether the uninstall confirmation is waiting for an answer.
    ///
    /// The front-end treats this like any other modal: the sidebar must not
    /// expand or take clicks under the scrim.
    pub fn uninstall_pending(&self) -> bool {
        self.machine.uninstall_confirm.is_some()
    }

    /// Drop a pending uninstall without deleting anything.
    pub fn cancel_uninstall(&mut self) {
        if self.machine.uninstall_confirm.take().is_some() {
            self.feed.status = t!("core_app_uninstall_001").to_string();
            self.log(t!("core_app_uninstall_002").to_string());
        }
    }

    /// Rename an installed version by renaming its directory.
    ///
    /// Returns whether the list now shows the new name. A rejected name keeps
    /// the editor open so it can be corrected; the reason is in `status`.
    pub fn rename_version(&mut self, dir: &str, new_name: &str) -> bool {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            self.feed.status = t!("core_app_uninstall_003").to_string();
            return false;
        }
        if !self
            .library
            .all_versions
            .iter()
            .any(|version| version.dir == dir)
        {
            self.feed.status = t!("core_app_uninstall_004", dir = dir).to_string();
            self.log(self.feed.status.clone());
            return false;
        }
        if new_name == dir {
            return true;
        }
        // The training JVM has the instance directory open and is writing its
        // AOT cache there; moving it would break the run and the cache.
        if self.pages.aot.training.as_deref() == Some(dir) {
            self.feed.status = t!("core_app_uninstall_005", dir = dir).to_string();
            self.log(self.feed.status.clone());
            return false;
        }
        let mut warning = None;
        if let Err(error) = discover::rename_version(&self.env.root, dir, new_name) {
            // The directory move is the rename; the metadata rewrites happen
            // after it. If the old folder is gone and the new one is there,
            // report the move and say what could not be updated instead of
            // pretending nothing changed. A rejected move leaves both names.
            let versions = self.env.root.join("versions");
            if versions.join(dir).is_dir() || !versions.join(new_name).is_dir() {
                self.feed.status =
                    t!("core_app_uninstall_006", dir = dir, error = error).to_string();
                self.log(self.feed.status.clone());
                return false;
            }
            warning = Some(error);
        }

        self.machine.uninstall_confirm = None;
        self.machine.size_cache = None;
        self.library.all_versions = discover::scan(&self.env.root);
        self.clamp_selection();
        self.library.selected = self
            .library
            .all_versions
            .iter()
            .position(|version| version.dir == new_name)
            .unwrap_or(0);
        self.feed.status = match warning {
            Some(error) => t!(
                "core_app_uninstall_007",
                dir = dir,
                new_name = new_name,
                error = error
            )
            .to_string(),
            None => t!("core_app_uninstall_008", dir = dir, new_name = new_name).to_string(),
        };
        self.log(self.feed.status.clone());
        true
    }

    /// Show the selected version's folder in the system file manager.
    ///
    /// Only `versions/<dir>` is opened: libraries, assets and the JVM are
    /// shared, so "this instance's folder" never means the data root.
    pub fn request_open_folder(&mut self) {
        let Some(version) = self.selected_version() else {
            self.log(t!("core_app_uninstall_009").to_string());
            return;
        };
        let dir = self.env.root.join("versions").join(&version.dir);
        if !dir.is_dir() {
            self.log(t!("core_app_uninstall_010", arg1 = version.dir).to_string());
            return;
        }
        self.request_ui(UiRequest::OpenFolder(dir));
    }

    /// Ask, then delete on the second call.
    ///
    /// Only `versions/<dir>` goes away. Assets, libraries and the JVM are shared
    /// between versions, so a per-version delete has no business touching them.
    /// Loader profiles that inherit from the chosen version are removed with it:
    /// once their base is gone they cannot start, and leaving them behind would
    /// only fill the list with rows that fail at launch.
    pub fn request_uninstall(&mut self) {
        let Some(version) = self.selected_version().cloned() else {
            self.log(t!("core_app_uninstall_011").to_string());
            return;
        };

        let dependents = self.dependents_of(&version);
        if self.machine.uninstall_confirm.as_deref() != Some(version.dir.as_str()) {
            self.machine.uninstall_confirm = Some(version.dir.clone());
            self.feed.status = if dependents.is_empty() {
                t!(
                    "core_app_uninstall_012",
                    arg1 = version.dir,
                    arg2 = version.dir
                )
                .to_string()
            } else {
                t!(
                    "core_app_uninstall_051",
                    arg1 = version.dir,
                    arg2 = dependents.join(t!("core_app_uninstall_013").as_ref())
                )
                .to_string()
            };
            return;
        }

        self.machine.uninstall_confirm = None;
        self.uninstall(&version.dir, &dependents);
    }

    /// Directories of installed profiles that cannot start without `target`.
    fn dependents_of(&self, target: &LocalVersion) -> Vec<String> {
        self.library
            .all_versions
            .iter()
            .filter(|version| version.dir != target.dir && version.base_version() == target.id)
            .map(|version| version.dir.clone())
            .collect()
    }

    /// Remove `id` and `dependents` from disk, then from the in-memory list.
    ///
    /// A failure stops the batch rather than skipping the entry, and the caller
    /// is told what was already gone, so a half-finished uninstall never looks
    /// like a complete one.
    fn uninstall(&mut self, id: &str, dependents: &[String]) {
        let mut removed: Vec<String> = Vec::new();
        let mut freed = 0u64;
        let mut failure: Option<(String, std::io::Error)> = None;

        for target in std::iter::once(id.to_string()).chain(dependents.iter().cloned()) {
            if !crate::fsutil::is_plain_component(&target) {
                failure = Some((
                    target,
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        t!("core_app_uninstall_014").to_string(),
                    ),
                ));
                break;
            }
            let dir = self.env.root.join("versions").join(&target);
            let size = discover::dir_size(&dir);
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {
                    self.log(t!("core_app_uninstall_015", arg1 = dir.display()).to_string());
                    freed += size;
                    removed.push(target);
                }
                Err(error) => {
                    failure = Some((target, error));
                    break;
                }
            }
        }

        if removed.is_empty() {
            self.feed.status = match failure {
                Some((target, error)) => {
                    t!("core_app_uninstall_016", target = target, error = error).to_string()
                }
                None => t!("core_app_uninstall_017").to_string(),
            };
            self.log(self.feed.status.clone());
            return;
        }

        // Rescan rather than filtering in memory: what is on disk is the list.
        self.library.all_versions = discover::scan(&self.env.root);
        self.clamp_selection();

        // `libraries/` and `assets/` are shared by every version, so the delete
        // above only freed the profile. Reclaim what nothing on disk still
        // references — the alternative is a `.minecraft` that never shrinks. The
        // sweep stats and deletes thousands of files, so the main loop runs it on
        // a worker thread and reports back through [`App::handle_sweep`].
        self.machine.size_cache = None;
        self.request(Effect::Sweep(
            self.library
                .all_versions
                .iter()
                .map(|version| version.dir.clone())
                .collect(),
        ));
        self.library.selected = self
            .library
            .selected
            .min(self.library.all_versions.len().saturating_sub(1));

        // `removed` starts with the selected version, so index 0 is the one the
        // user asked for.
        let what = if removed.len() == 1 {
            removed[0].clone()
        } else {
            t!(
                "core_app_uninstall_018",
                arg1 = removed[0],
                arg2 = removed.len() - 1
            )
            .to_string()
        };
        let size = discover::human_size(freed);
        self.feed.status = match failure {
            None => t!("core_app_uninstall_019", what = what, size = size).to_string(),
            Some((target, error)) => t!(
                "core_app_uninstall_020",
                what = what,
                size = size,
                target = target,
                error = error
            )
            .to_string(),
        };
        self.log(self.feed.status.clone());
        self.log(t!("core_app_uninstall_021").to_string());
    }

    /// A worker's channel closed without a terminal report.
    ///
    /// Normal completion always sends one (the registry only reports this when
    /// none arrived), so the honest reading is "the thread died": panic, a
    /// failed thread spawn, or a process that ended it. The flows that would
    /// otherwise wait forever are unwound here.
    pub fn handle_task_gone(&mut self, kind: TaskKind) {
        let label = kind.label();
        self.log(t!("core_app_uninstall_022", label = label).to_string());
        match kind {
            TaskKind::Install | TaskKind::Repair | TaskKind::PackInstall => {
                if self.machine.install_running {
                    self.machine.install_running = false;
                    self.pages.download.stage = DownloadStage::Failed;
                    self.pages.download.error =
                        Some(t!("core_app_uninstall_023", label = label).to_string());
                }
                self.feed.status = t!("core_app_uninstall_024", label = label).to_string();
            }
            TaskKind::Session => {
                // The launch flow is parked on this refresh; without clearing it
                // every later launch would answer "正在刷新登录令牌".
                let pending = self.machine.pending.take();
                if self.machine.refreshing.take().is_some() {
                    self.feed.status = t!("core_app_uninstall_025").to_string();
                }
                // A training run waiting for that refresh must not keep the
                // version directory locked for the rest of the session.
                if let Some(PendingLaunch::TrainAot { .. }) = pending {
                    self.pages.aot.playing = false;
                    self.pages.aot.assembling = false;
                    self.pages.aot.note = Some(t!("core_app_uninstall_026").to_string());
                    self.pages.aot.training = None;
                    self.feed.status = t!("core_app_uninstall_027").to_string();
                }
            }
            TaskKind::Login => {
                if self.nav.screen == Screen::Login
                    && matches!(self.pages.login.step, LoginStep::Waiting { .. })
                {
                    self.pages.login.step =
                        LoginStep::Failed(t!("core_app_uninstall_028", label = label).to_string());
                }
                self.feed.status = t!("core_app_uninstall_029", label = label).to_string();
            }
            TaskKind::JavaInstall | TaskKind::JavaList => {
                self.feed.status = t!("core_app_uninstall_030", label = label).to_string();
            }
            TaskKind::Aria2Install => {
                // The card would otherwise keep its button disabled forever.
                self.pages.aria2.dep.downloading = false;
                self.feed.status = t!("core_app_uninstall_031", label = label).to_string();
            }
            #[cfg(target_os = "linux")]
            TaskKind::GamescopeInstall => {
                self.pages.gamescope.dep.downloading = false;
                self.feed.status = t!("core_app_uninstall_049", label = label).to_string();
            }
            TaskKind::TinyRemapperInstall => {
                // Same: a dead worker must not leave the card stuck on 下载中.
                self.pages.tiny_remapper.dep.downloading = false;
                self.feed.status = t!("core_app_uninstall_032", label = label).to_string();
            }
            TaskKind::ArthasInstall => {
                // Arthas is optional, but its card still owns the button.
                self.pages.arthas.dep.downloading = false;
                self.feed.status = t!("core_app_uninstall_033", label = label).to_string();
            }
            TaskKind::ArthasLatest => {
                // Otherwise the card would keep saying it is still checking.
                self.pages.arthas.fetching = false;
                self.pages.arthas.latest_error =
                    Some(t!("core_app_uninstall_034", label = label).to_string());
                self.feed.status = t!("core_app_uninstall_035", label = label).to_string();
            }
            TaskKind::Disk => {
                self.pages.disk.busy = false;
                self.feed.status = t!("core_app_uninstall_036").to_string();
            }
            TaskKind::Game => {
                self.feed.status = t!("core_app_uninstall_037").to_string();
            }
            TaskKind::Aot => {
                // A dead training thread would otherwise keep the button
                // answering "已有 AOT 训练在进行" for the rest of the session.
                if self.pages.aot.training.take().is_some() {
                    self.pages.aot.assembling = false;
                    self.feed.status = t!("core_app_uninstall_038", label = label).to_string();
                }
            }
            TaskKind::ModSearch => {
                self.pages.mods.list.searching = false;
                self.pages.mods.list.error =
                    Some(t!("core_app_uninstall_039", label = label).to_string());
                self.feed.status = t!("core_app_uninstall_040", label = label).to_string();
            }
            TaskKind::ModVersions => {
                self.pages.mods.list.loading_versions = false;
                self.pages.mods.list.error =
                    Some(t!("core_app_uninstall_041", label = label).to_string());
                self.feed.status = t!("core_app_uninstall_042", label = label).to_string();
            }
            TaskKind::ModInstall => {
                self.pages.mods.installing = false;
                self.pages.mods.list.error =
                    Some(t!("core_app_uninstall_043", label = label).to_string());
                self.feed.status = t!("core_app_uninstall_044", label = label).to_string();
            }
            TaskKind::PackSearch => {
                self.pages.modpacks.list.searching = false;
                self.pages.modpacks.list.error =
                    Some(t!("core_app_uninstall_045", label = label).to_string());
                self.feed.status = t!("core_app_uninstall_046", label = label).to_string();
            }
            TaskKind::PackVersions => {
                self.pages.modpacks.list.loading_versions = false;
                self.pages.modpacks.list.error =
                    Some(t!("core_app_uninstall_047", label = label).to_string());
                self.feed.status = t!("core_app_uninstall_048", label = label).to_string();
            }
            TaskKind::PackExport => {
                self.feed.status = t!("core_app_uninstall_049", label = label).to_string();
            }
            TaskKind::Versions
            | TaskKind::Sweep
            | TaskKind::Clipboard
            | TaskKind::LaunchCommand
            | TaskKind::Music
            | TaskKind::Measure
            | TaskKind::ModRemove
            | TaskKind::Arthas => {}
        }
    }

    /// Go back to the main screen without closing the page that was open.
    ///
    /// The sidebar switches pages; it is not a close button. Whatever the page
    /// holds (a picker's search and filter, a music queue that is still playing,
    /// a runtime list) stays exactly as it was, so coming back is returning to the
    /// same place instead of starting over.
    pub fn show_main(&mut self) {
        if self.nav.screen == Screen::Login {
            self.close_login();
        }
        self.nav.screen = Screen::Main;
    }

    /// Open the settings page.
    pub fn open_settings(&mut self) {
        if self.nav.screen == Screen::Login {
            self.close_login();
        }
        self.nav.screen = Screen::Settings;
    }

    /// Make `account` the active one and remember which file it is.
    ///
    /// The file name, not the player name, is the identity: two sessions of the
    /// same player are told apart by nothing else. Only the name is written to
    /// the config; the tokens stay in the account file.
    pub(super) fn set_account(&mut self, account: Account) {
        self.config.settings.account = account
            .file()
            .and_then(|file| file.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.library.account = account;
    }

    /// Restore the account recorded in `config.toml`.
    ///
    /// A config naming a file the user has since deleted is not an error: the
    /// startup default (the newest account) stays, and the stale name is
    /// replaced with the account actually in use so the next save is accurate.
    pub fn restore_account(&mut self) {
        let saved = self.config.settings.account.clone();
        if saved.is_empty() {
            return;
        }
        let found = self.library.accounts.iter().position(|account| {
            account.file.file_name().and_then(|name| name.to_str()) == Some(saved.as_str())
        });
        match found {
            Some(index) => {
                let saved = self.library.accounts[index].clone();
                self.set_account(Account::from_saved(&saved));
                self.pages.accounts_ui.selected = index;
            }
            None => {
                let current = self.library.account.clone();
                self.set_account(current);
            }
        }
    }

    /// Apply the result of the background sweep an uninstall started.
    pub fn handle_sweep(&mut self, sweep: cleanup::Sweep) {
        let note = sweep.note();
        if !note.is_empty() {
            self.log(note.trim_start_matches('；').to_string());
        }
        if let Some(detail) = sweep.detail() {
            self.log(detail);
        }
        // The status may already describe something else; only append when it is
        // still the uninstall this sweep belongs to.
        if self
            .feed
            .status
            .starts_with(t!("core_app_uninstall_050").as_ref())
        {
            self.feed.status.push_str(&note);
        }
    }
}
