use super::*;

impl App {
    // ---- AOT training ----

    /// Start an AOT training run for the selected version.
    ///
    /// Loader installs are accepted as well. Their custom class loader keeps the
    /// game and mod classes out of the cache, but the JDK and the loader's own
    /// classes still enter it, which shortens startup. The cache is keyed by the
    /// class path, so changing the install invalidates it and it has to be
    /// trained again.
    pub fn start_aot_training(&mut self) {
        if self.pages.aot.training.is_some() {
            self.feed.status = t!("core_app_aot_training_001").to_string();
            return;
        }
        if self.machine.refreshing.is_some() {
            self.feed.status = t!("core_app_aot_training_002").to_string();
            return;
        }
        let Some(version) = self.selected_version() else {
            self.feed.status = t!("core_app_aot_training_003").to_string();
            return;
        };
        if !version.has_profile || !version.has_jar {
            self.feed.status = t!("core_app_aot_training_004").to_string();
            return;
        }
        let dir = version.dir.clone();
        self.pages.aot = AotProgress {
            training: Some(dir.clone()),
            ..AotProgress::default()
        };
        self.feed.status = t!("core_app_aot_training_005", dir = dir).to_string();
        self.log(t!("core_app_aot_training_006", dir = dir).to_string());
        // The training game is a real launch: refresh a signed-in session first
        // so it can join online servers while it runs. An offline account has
        // nothing to refresh, and the log says where that leaves it.
        match &self.library.account {
            Account::SignedIn { file, .. } => {
                let file = file.clone();
                self.machine.pending = Some(PendingLaunch::TrainAot { dir });
                self.machine.refreshing = Some(file.clone());
                self.feed.status = t!("core_app_aot_training_007").to_string();
                self.log(t!("core_app_aot_training_008").to_string());
                self.request(Effect::RefreshSession(file));
            }
            Account::Offline { name, .. } => {
                let name = name.clone();
                self.log(t!("core_app_aot_training_009").to_string());
                self.begin_aot_training(dir, launch::Credentials::offline(&name));
            }
            Account::SignedOut => {
                self.log(t!("core_app_aot_training_010").to_string());
                self.begin_aot_training(dir, launch::Credentials::offline("Player"));
            }
        }
    }

    /// Queue the training run once its identity is settled.
    pub(super) fn begin_aot_training(&mut self, dir: String, credentials: launch::Credentials) {
        let who = if credentials.user_type == "msa" {
            t!("core_app_aot_training_011", arg1 = credentials.username).to_string()
        } else {
            t!("core_app_aot_training_012", arg1 = credentials.username).to_string()
        };
        self.log(t!("core_app_aot_training_013", who = who).to_string());
        self.request(Effect::TrainAot { dir, credentials });
    }

    /// Apply an AOT training event.
    pub fn handle_aot_event(&mut self, event: crate::aot::Event) {
        use crate::aot::Event;
        let version = match &event {
            Event::Preparing { version, .. }
            | Event::Progress { version, .. }
            | Event::Menu { version, .. }
            | Event::Assembling { version, .. }
            | Event::Finished { version, .. }
            | Event::Skipped { version, .. }
            | Event::Failed { version, .. } => version.clone(),
        };
        // The run a page shows is the run this app tracks; a late event from a
        // run the player cancelled or replaced must not move the new one.
        if self.pages.aot.training.as_deref() != Some(version.as_str()) {
            return;
        }
        match event {
            Event::Preparing { message, .. } => {
                self.pages.aot.reset();
                self.feed.status = message.clone();
                self.log(message);
            }
            Event::Progress { loaded, total, .. } => {
                self.pages.aot.loaded = loaded;
                self.pages.aot.total = total;
                // The game is gone; the assembler owns the status line now.
                if self.pages.aot.assembling {
                    return;
                }
                self.feed.status = if self.pages.aot.playing {
                    // The game is running: the class count is no longer the
                    // point, the player quitting is.
                    t!("core_app_aot_training_014", loaded = loaded).to_string()
                } else if total > 0 {
                    t!("core_app_aot_training_015", loaded = loaded, total = total).to_string()
                } else {
                    t!("core_app_aot_training_016", loaded = loaded).to_string()
                };
            }
            Event::Menu { loaded, .. } => {
                self.pages.aot.playing = true;
                self.pages.aot.loaded = loaded.max(self.pages.aot.loaded);
                self.feed.status = t!("core_app_aot_training_017").to_string();
                self.log(t!("core_app_aot_training_018").to_string());
            }
            Event::Assembling { elapsed_secs, .. } => {
                let first = !self.pages.aot.assembling;
                self.pages.aot.assembling = true;
                self.pages.aot.playing = false;
                self.pages.aot.loaded = self.pages.aot.loaded.max(self.pages.aot.total);
                self.feed.status = t!(
                    "core_app_aot_training_019",
                    arg1 = elapsed_secs / 60,
                    arg2 = elapsed_secs % 60
                )
                .to_string();
                if first {
                    self.log(t!("core_app_aot_training_020").to_string());
                }
            }
            Event::Finished {
                loaded,
                total,
                code_entries,
                java_major,
                java_version,
                ..
            } => {
                self.pages.aot.playing = false;
                let code = if code_entries > 0 {
                    t!("core_app_aot_training_021", code_entries = code_entries).to_string()
                } else {
                    String::new()
                };
                let note = t!(
                    "core_app_aot_training_022",
                    java_major = java_major,
                    java_version = java_version,
                    loaded = loaded,
                    total = total,
                    code = code
                )
                .to_string();
                self.pages.aot.assembling = false;
                self.pages.aot.note = Some(note.clone());
                self.pages.aot.training = None;
                // The list reads the cache flag from disk; a rescan is what makes
                // the row show "AOT Cache 是" without a manual refresh.
                self.refresh_versions();
                self.feed.status = note.clone();
                self.log(note);
            }
            Event::Skipped { reason, .. } => {
                self.pages.aot.note =
                    Some(t!("core_app_aot_training_023", reason = reason).to_string());
                self.pages.aot.playing = false;
                self.pages.aot.training = None;
                self.feed.status = t!("core_app_aot_training_024", reason = reason).to_string();
                self.log(t!("core_app_aot_training_025", reason = reason).to_string());
            }
            Event::Failed { reason, .. } => {
                self.pages.aot.playing = false;
                self.pages.aot.assembling = false;
                self.pages.aot.note =
                    Some(t!("core_app_aot_training_026", reason = reason).to_string());
                self.pages.aot.training = None;
                self.feed.status = t!("core_app_aot_training_027").to_string();
                self.log(t!("core_app_aot_training_028", reason = reason).to_string());
            }
        }
    }

    /// Keep the selection inside the scanned list.
    pub(super) fn clamp_selection(&mut self) {
        if self.library.selected >= self.library.all_versions.len() {
            self.library.selected = self.library.all_versions.len().saturating_sub(1);
        }
    }

    pub fn selected_version(&self) -> Option<&LocalVersion> {
        self.library.all_versions.get(self.library.selected)
    }

    /// Ask the main loop for a side effect.
    ///
    /// Used by the state machine itself and, for the one request that has to wait
    /// for a busy worker, by the loop to put it back.
    pub fn request(&mut self, effect: Effect) {
        self.machine.request(effect);
    }

    /// Record a request for the desktop front-end.
    pub fn request_ui(&mut self, request: UiRequest) {
        self.machine.request_ui(request);
    }

    /// Every desktop request queued since the last drain.
    pub fn take_ui_requests(&mut self) -> Vec<UiRequest> {
        self.machine.take_ui_requests()
    }

    /// The requests queued so far, for tests.
    #[cfg(test)]
    pub fn ui_requests(&self) -> &[UiRequest] {
        self.machine.ui_requests()
    }

    /// Everything the main loop has to do before the next frame.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        self.machine.take_effects()
    }

    /// Read-only view of what is queued, without consuming it, for tests.
    #[cfg(test)]
    pub fn effects(&self) -> &[Effect] {
        self.machine.effects()
    }

    /// Append one line to the status pane and the log.
    pub fn log(&mut self, line: impl Into<String>) {
        self.feed.push(line.into());
    }

    pub fn selected_dir(&self) -> Option<PathBuf> {
        let version = self.selected_version()?;
        // The directory name is the identity, not the JSON id: a profile whose
        // own id disagrees with its folder still lives in the folder.
        Some(self.env.root.join("versions").join(&version.dir))
    }

    /// The selected version directory's size, once something has measured it.
    ///
    /// The state machine never walks the tree itself: a version with a filled
    /// `mods/` can hold tens of thousands of files, and the details pane asks on
    /// every frame. The front-end measures off the UI thread and reports back
    /// through [`App::set_measured_size`]. Any change to what is on disk goes
    /// through `App::reload` or `App::uninstall`, which drop the cache.
    pub fn selected_size(&self) -> Option<u64> {
        let dir = self.selected_dir()?;
        match &self.machine.size_cache {
            Some((cached, size)) if *cached == dir => Some(*size),
            _ => None,
        }
    }

    /// The directory the front-end should measure, when the cached answer is
    /// stale or absent.
    pub fn size_to_measure(&self) -> Option<PathBuf> {
        let dir = self.selected_dir()?;
        match &self.machine.size_cache {
            Some((cached, _)) if *cached == dir => None,
            _ => Some(dir),
        }
    }

    /// Record a measurement made off the UI thread.
    pub fn set_measured_size(&mut self, dir: PathBuf, size: u64) {
        self.machine.size_cache = Some((dir, size));
    }
}
