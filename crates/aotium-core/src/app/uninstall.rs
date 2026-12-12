use super::*;

impl App {
    // ---- uninstalling ----

    /// What a confirmation dialog needs: the version, what depends on it, and
    /// how much disk it occupies.
    pub fn uninstall_plan(&mut self) -> Option<(String, Vec<String>, Option<u64>)> {
        // Only a pending question has a plan: without this the dialog renders on
        // every frame in which some version happens to be selected.
        self.uninstall_confirm.as_ref()?;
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
        self.uninstall_confirm.is_some()
    }

    /// Drop a pending uninstall without deleting anything.
    pub fn cancel_uninstall(&mut self) {
        if self.uninstall_confirm.take().is_some() {
            self.status = "已取消卸载".to_string();
            self.log("已取消卸载");
        }
    }

    /// Rename an installed version by renaming its directory.
    ///
    /// Returns whether the list now shows the new name. A rejected name keeps
    /// the editor open so it can be corrected; the reason is in `status`.
    pub fn rename_version(&mut self, dir: &str, new_name: &str) -> bool {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            self.status = "版本名不能为空".to_string();
            return false;
        }
        if !self.all_versions.iter().any(|version| version.dir == dir) {
            self.status = format!("版本 {dir} 已不在列表中，无法重命名");
            self.log(self.status.clone());
            return false;
        }
        if new_name == dir {
            return true;
        }
        // The training JVM has the instance directory open and is writing its
        // AOT cache there; moving it would break the run and the cache.
        if self.aot.training.as_deref() == Some(dir) {
            self.status = format!("{dir} 正在做 AOT 训练，无法重命名");
            self.log(self.status.clone());
            return false;
        }
        let mut warning = None;
        if let Err(error) = discover::rename_version(&self.root, dir, new_name) {
            // The directory move is the rename; the metadata rewrites happen
            // after it. If the old folder is gone and the new one is there,
            // report the move and say what could not be updated instead of
            // pretending nothing changed. A rejected move leaves both names.
            let versions = self.root.join("versions");
            if versions.join(dir).is_dir() || !versions.join(new_name).is_dir() {
                self.status = format!("重命名 {dir} 失败：{error}");
                self.log(self.status.clone());
                return false;
            }
            warning = Some(error);
        }

        self.uninstall_confirm = None;
        self.size_cache = None;
        self.all_versions = discover::scan(&self.root);
        self.clamp_selection();
        self.selected = self
            .all_versions
            .iter()
            .position(|version| version.dir == new_name)
            .unwrap_or(0);
        self.status = match warning {
            Some(error) => format!("已把 {dir} 重命名为 {new_name}，但元数据未完全更新：{error}"),
            None => format!("已把 {dir} 重命名为 {new_name}"),
        };
        self.log(self.status.clone());
        true
    }

    /// Show the selected version's folder in the system file manager.
    ///
    /// Only `versions/<dir>` is opened: libraries, assets and the JVM are
    /// shared, so "this instance's folder" never means the data root.
    pub fn request_open_folder(&mut self) {
        let Some(version) = self.selected_version() else {
            self.log("没有可打开的版本");
            return;
        };
        let dir = self.root.join("versions").join(&version.dir);
        if !dir.is_dir() {
            self.log(format!("versions/{} 不存在，无法打开", version.dir));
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
            self.log("没有可卸载的版本");
            return;
        };

        let dependents = self.dependents_of(&version);
        if self.uninstall_confirm.as_deref() != Some(version.dir.as_str()) {
            self.uninstall_confirm = Some(version.dir.clone());
            self.status = if dependents.is_empty() {
                format!("确认卸载 {}（删除 versions/{}）", version.dir, version.dir)
            } else {
                format!(
                    "确认卸载 {}，连同依赖它的 {}",
                    version.dir,
                    dependents.join("、")
                )
            };
            return;
        }

        self.uninstall_confirm = None;
        self.uninstall(&version.dir, &dependents);
    }

    /// Directories of installed profiles that cannot start without `target`.
    fn dependents_of(&self, target: &LocalVersion) -> Vec<String> {
        self.all_versions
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
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "不是合法的版本目录名"),
                ));
                break;
            }
            let dir = self.root.join("versions").join(&target);
            let size = discover::dir_size(&dir);
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => {
                    self.log(format!("已删除 {}", dir.display()));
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
            self.status = match failure {
                Some((target, error)) => format!("卸载 {target} 失败：{error}"),
                None => "没有可卸载的版本".to_string(),
            };
            self.log(self.status.clone());
            return;
        }

        // Rescan rather than filtering in memory: what is on disk is the list.
        self.all_versions = discover::scan(&self.root);
        self.clamp_selection();

        // `libraries/` and `assets/` are shared by every version, so the delete
        // above only freed the profile. Reclaim what nothing on disk still
        // references — the alternative is a `.minecraft` that never shrinks. The
        // sweep stats and deletes thousands of files, so the main loop runs it on
        // a worker thread and reports back through [`App::handle_sweep`].
        self.size_cache = None;
        self.request(Effect::Sweep(
            self.all_versions
                .iter()
                .map(|version| version.dir.clone())
                .collect(),
        ));
        self.selected = self.selected.min(self.all_versions.len().saturating_sub(1));

        // `removed` starts with the selected version, so index 0 is the one the
        // user asked for.
        let what = if removed.len() == 1 {
            removed[0].clone()
        } else {
            format!("{} 及其 {} 个依赖版本", removed[0], removed.len() - 1)
        };
        let size = discover::human_size(freed);
        self.status = match failure {
            None => format!("已卸载 {what}（释放 {size}）"),
            Some((target, error)) => {
                format!("已卸载 {what}（释放 {size}），{target} 失败：{error}")
            }
        };
        self.log(self.status.clone());
        self.log("正在清理共享库和资源…");
    }

    /// A worker's channel closed without a terminal report.
    ///
    /// Normal completion always sends one (the registry only reports this when
    /// none arrived), so the honest reading is "the thread died": panic, a
    /// failed thread spawn, or a process that ended it. The flows that would
    /// otherwise wait forever are unwound here.
    pub fn handle_task_gone(&mut self, kind: TaskKind) {
        let label = kind.label();
        self.log(format!("{label}后台任务意外结束，没有报告结果"));
        match kind {
            TaskKind::Install | TaskKind::Repair | TaskKind::PackInstall => {
                if self.install_running {
                    self.install_running = false;
                    self.download.stage = DownloadStage::Failed;
                    self.download.error = Some(format!("{label}线程意外结束"));
                }
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::Session => {
                // The launch flow is parked on this refresh; without clearing it
                // every later launch would answer "正在刷新登录令牌".
                let pending = self.pending.take();
                if self.refreshing.take().is_some() {
                    self.status = "令牌刷新失败".to_string();
                }
                // A training run waiting for that refresh must not keep the
                // version directory locked for the rest of the session.
                if let Some(PendingLaunch::TrainAot { .. }) = pending {
                    self.aot.playing = false;
                    self.aot.assembling = false;
                    self.aot.note = Some("AOT 训练失败：令牌刷新线程意外结束".to_string());
                    self.aot.training = None;
                    self.status = "AOT 训练失败".to_string();
                }
            }
            TaskKind::Login => {
                if self.screen == Screen::Login
                    && matches!(self.login.step, LoginStep::Waiting { .. })
                {
                    self.login.step = LoginStep::Failed(format!("{label}线程意外结束"));
                }
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::JavaInstall | TaskKind::JavaList => {
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::Aria2Install => {
                // The card would otherwise keep its button disabled forever.
                self.aria2.dep.downloading = false;
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::TinyRemapperInstall => {
                // Same: a dead worker must not leave the card stuck on 下载中.
                self.tiny_remapper.dep.downloading = false;
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::ArthasInstall => {
                // Arthas is optional, but its card still owns the button.
                self.arthas.dep.downloading = false;
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::ArthasLatest => {
                // Otherwise the card would keep saying it is still checking.
                self.arthas.fetching = false;
                self.arthas.latest_error = Some(format!("{label}线程意外结束"));
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::Disk => {
                self.disk.busy = false;
                self.status = "磁盘清理：后台任务意外结束".to_string();
            }
            TaskKind::Game => {
                self.status = "游戏进程：等待线程意外结束".to_string();
            }
            TaskKind::Aot => {
                // A dead training thread would otherwise keep the button
                // answering "已有 AOT 训练在进行" for the rest of the session.
                if self.aot.training.take().is_some() {
                    self.aot.assembling = false;
                    self.status = format!("{label}：后台任务意外结束");
                }
            }
            TaskKind::ModSearch => {
                self.mods.list.searching = false;
                self.mods.list.error = Some(format!("{label}线程意外结束"));
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::ModVersions => {
                self.mods.list.loading_versions = false;
                self.mods.list.error = Some(format!("{label}线程意外结束"));
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::ModInstall => {
                self.mods.installing = false;
                self.mods.list.error = Some(format!("{label}线程意外结束"));
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::PackSearch => {
                self.modpacks.list.searching = false;
                self.modpacks.list.error = Some(format!("{label}线程意外结束"));
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::PackVersions => {
                self.modpacks.list.loading_versions = false;
                self.modpacks.list.error = Some(format!("{label}线程意外结束"));
                self.status = format!("{label}：后台任务意外结束");
            }
            TaskKind::PackExport => {
                self.status = format!("{label}：后台任务意外结束");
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
        if self.screen == Screen::Login {
            self.close_login();
        }
        self.screen = Screen::Main;
    }

    /// Open the settings page.
    pub fn open_settings(&mut self) {
        if self.screen == Screen::Login {
            self.close_login();
        }
        self.screen = Screen::Settings;
    }

    /// Make `account` the active one and remember which file it is.
    ///
    /// The file name, not the player name, is the identity: two sessions of the
    /// same player are told apart by nothing else. Only the name is written to
    /// the config; the tokens stay in the account file.
    pub(super) fn set_account(&mut self, account: Account) {
        self.settings.account = account
            .file()
            .and_then(|file| file.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.account = account;
    }

    /// Restore the account recorded in `配置.toml`.
    ///
    /// A config naming a file the user has since deleted is not an error: the
    /// startup default (the newest account) stays, and the stale name is
    /// replaced with the account actually in use so the next save is accurate.
    pub fn restore_account(&mut self) {
        let saved = self.settings.account.clone();
        if saved.is_empty() {
            return;
        }
        let found = self.accounts.iter().position(|account| {
            account.file.file_name().and_then(|name| name.to_str()) == Some(saved.as_str())
        });
        match found {
            Some(index) => {
                let saved = self.accounts[index].clone();
                self.set_account(Account::from_saved(&saved));
                self.accounts_ui.selected = index;
            }
            None => {
                let current = self.account.clone();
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
        if self.status.starts_with("已卸载") {
            self.status.push_str(&note);
        }
    }
}
