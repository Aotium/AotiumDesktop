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
            self.feed.status = "已有 AOT 训练在进行".to_string();
            return;
        }
        if self.machine.refreshing.is_some() {
            self.feed.status = "正在刷新登录令牌，请稍候".to_string();
            return;
        }
        let Some(version) = self.selected_version() else {
            self.feed.status = "未选择版本".to_string();
            return;
        };
        if !version.has_profile || !version.has_jar {
            self.feed.status = "版本文件不完整，无法训练".to_string();
            return;
        }
        let dir = version.dir.clone();
        self.pages.aot = AotProgress {
            training: Some(dir.clone()),
            ..AotProgress::default()
        };
        self.feed.status = format!("准备 AOT 训练：{dir}");
        self.log(format!(
            "开始 AOT 训练 {dir}（会启动一次游戏；进游戏后想玩多久就玩多久，准备好了自己退出，缓存会更大）"
        ));
        // The training game is a real launch: refresh a signed-in session first
        // so it can join online servers while it runs. An offline account has
        // nothing to refresh, and the log says where that leaves it.
        match &self.library.account {
            Account::SignedIn { file, .. } => {
                let file = file.clone();
                self.machine.pending = Some(PendingLaunch::TrainAot { dir });
                self.machine.refreshing = Some(file.clone());
                self.feed.status = "刷新登录令牌…".to_string();
                self.log("训练前刷新登录令牌");
                self.request(Effect::RefreshSession(file));
            }
            Account::Offline { name, .. } => {
                let name = name.clone();
                self.log("训练使用离线身份：训练期间无法进入正版服务器");
                self.begin_aot_training(dir, launch::Credentials::offline(&name));
            }
            Account::SignedOut => {
                self.log("没有账户：训练使用离线身份，训练期间无法进入正版服务器");
                self.begin_aot_training(dir, launch::Credentials::offline("Player"));
            }
        }
    }

    /// Queue the training run once its identity is settled.
    pub(super) fn begin_aot_training(&mut self, dir: String, credentials: launch::Credentials) {
        let who = if credentials.user_type == "msa" {
            format!("正版会话（{}）", credentials.username)
        } else {
            format!("离线（{}）", credentials.username)
        };
        self.log(format!("训练启动身份：{who}"));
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
                    format!("游戏已启动：玩到你想要的深度后退出游戏（已加载 {loaded} 个类，训练会一直等到你退出）")
                } else if total > 0 {
                    format!("AOT 训练：{loaded} / {total} 个类")
                } else {
                    format!("AOT 训练：已加载 {loaded} 个类")
                };
            }
            Event::Menu { loaded, .. } => {
                self.pages.aot.playing = true;
                self.pages.aot.loaded = loaded.max(self.pages.aot.loaded);
                self.feed.status =
                    "游戏已到主菜单：请自行退出游戏，训练会一直等到你退出".to_string();
                self.log("游戏已到主菜单：现在开始玩。启动器不会再自动结束游戏——玩得越久，缓存里的类和方法越多。想结束时正常退出游戏即可。");
            }
            Event::Assembling { elapsed_secs, .. } => {
                let first = !self.pages.aot.assembling;
                self.pages.aot.assembling = true;
                self.pages.aot.playing = false;
                self.pages.aot.loaded = self.pages.aot.loaded.max(self.pages.aot.total);
                self.feed.status = format!(
                    "正在组装 AOT 缓存（JEP 544 编译代码，可能需要十几分钟；已用 {} 分 {} 秒）",
                    elapsed_secs / 60,
                    elapsed_secs % 60
                );
                if first {
                    self.log("游戏已退出，正在组装 AOT 缓存（JEP 544 编译代码，可能需要十几分钟）");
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
                    format!("，含 {code_entries} 段编译代码")
                } else {
                    String::new()
                };
                let note = format!(
                    "AOT 缓存已生成（Java {java_major} {java_version}，{loaded}/{total} 个类{code}）"
                );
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
                self.pages.aot.note = Some(format!("跳过 AOT：{reason}"));
                self.pages.aot.playing = false;
                self.pages.aot.training = None;
                self.feed.status = format!("跳过 AOT：{reason}");
                self.log(format!("跳过 AOT 训练：{reason}"));
            }
            Event::Failed { reason, .. } => {
                self.pages.aot.playing = false;
                self.pages.aot.assembling = false;
                self.pages.aot.note = Some(format!("AOT 训练失败：{reason}"));
                self.pages.aot.training = None;
                self.feed.status = "AOT 训练失败".to_string();
                self.log(format!("AOT 训练失败：{reason}"));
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
