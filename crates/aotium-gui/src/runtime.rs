//! The event loop: keys, worker reports and the tasks they spawn.

use super::*;
use crate::platform::{gui_key, gui_mnemonic, Key};

impl Launcher {
    fn close_sandbox_warning(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        {
            let open = self.chrome.sandbox_warning || self.chrome.xfilter_warning;
            if open {
                self.chrome.sandbox_warning = false;
                self.chrome.xfilter_warning = false;
            }
            open
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Keyboard navigation for the custom-drawn UI.
    ///
    /// Tab walks the focus queue, Enter runs the highlighted element, and
    /// Left/Right step a highlighted slider. Typing still belongs to a focused
    /// text field; Tab returns focus to the window root first so the next key
    /// cannot be swallowed by an input.
    pub(crate) fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // F1 is the direct shortcut for Help → About, beside Alt+H then A.
        if event.keystroke.key.eq_ignore_ascii_case("f1")
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.platform
        {
            self.open_about(cx);
            return;
        }
        // Menu mnemonics come first: Alt+F must reach the title bar, not the
        // focused text field or the focus walk.
        if let Some(letter) = gui_mnemonic(&event.keystroke) {
            if self.on_mnemonic(letter, cx) {
                cx.notify();
            }
            return;
        }
        let Some(code) = gui_key(&event.keystroke) else {
            return;
        };
        // The inline rename field owns Enter and Escape while it is open. Done
        // before focus navigation so Enter confirms the name instead of
        // activating the highlighted row behind the editor.
        if self.views.rename.dir.is_some() {
            match code {
                Key::Enter => {
                    self.commit_rename(cx);
                    return;
                }
                Key::Escape => {
                    self.cancel_rename(cx);
                    return;
                }
                _ => {}
            }
        }
        match code {
            Key::Tab | Key::BackTab => {
                window.focus(&self.focus.handle, cx);
                if focus::move_next(cx, code == Key::BackTab) {
                    cx.notify();
                }
            }
            Key::Enter => {
                if focus::activate(cx, self, window) {
                    cx.notify();
                }
            }
            Key::Escape => {
                // A dialog takes precedence over the title bar menu.
                if self.chrome.about_open {
                    self.close_about(cx);
                    cx.notify();
                } else if self.close_sandbox_warning() || self.chrome.titlebar_menu.take().is_some()
                {
                    cx.notify();
                }
            }
            Key::Left | Key::Right => {
                let delta = if code == Key::Left { -1 } else { 1 };
                if focus::adjust(cx, delta, self, window) {
                    cx.notify();
                }
            }
        }
    }

    /// Run the effects the state machine queued.
    ///
    /// Worker reports reach the state machine through [`tasks::Tasks`], which
    /// calls back into this method after delivering them, so effects queued by
    /// a report (an AOT training run after an install, a retried refresh) start
    /// without waiting for the next key press.
    pub(crate) fn step(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        self.expire_xfilter_debug();
        if self.shell.blocked {
            // Do not even drain the queues: every effect writes to a data
            // directory someone else is using.
            self.state.take_effects();
            self.state.take_ui_requests();
            return;
        }
        // Every path that can change theme or account goes through here (keys,
        // mouse handlers and worker reports), so this is where the config is
        // written.
        self.persist_settings();
        let mut changed = self.observe_loading();

        // Desktop requests first: they are cheap and one of them starts the
        // audio worker, which the effects below never touch.
        for request in self.state.take_ui_requests() {
            changed = true;
            match request {
                UiRequest::Copy { text, warning } => {
                    let (sender, receiver) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = sender.send((copy_to_clipboard(&text), warning));
                    });
                    self.shell.tasks.watch(
                        TaskKind::Clipboard,
                        receiver,
                        deliver_clipboard,
                        clipboard_done,
                    );
                }
                UiRequest::OpenBrowser(url) => match open_browser(&url) {
                    Ok(()) => self.state.log(t!("gui_runtime_001", url = url).to_string()),
                    Err(error) => self
                        .state
                        .log(t!("gui_runtime_002", error = error).to_string()),
                },
                UiRequest::OpenFolder(path) => match open_folder(&path) {
                    Ok(()) => self
                        .state
                        .log(t!("gui_runtime_003", arg1 = path.display()).to_string()),
                    Err(error) => self.state.log(
                        t!("gui_runtime_004", arg1 = path.display(), error = error).to_string(),
                    ),
                },
                UiRequest::Audio(command) => self.send_audio(command, cx),
            }
        }

        for effect in self.state.take_effects() {
            changed = true;
            match effect {
                Effect::RefreshSession(file) => {
                    if self.shell.tasks.running(TaskKind::Session) {
                        // One refresh at a time. The request stays queued and is
                        // picked up by the `step` the running worker's bridge
                        // calls when its channel closes.
                        self.state.request(Effect::RefreshSession(file));
                    } else {
                        let rx = session::spawn_refresh(file);
                        self.shell.tasks.watch(
                            TaskKind::Session,
                            rx,
                            deliver_session,
                            session_done,
                        );
                    }
                }
                Effect::Login(identity) => {
                    let rx = login::spawn(
                        self.shell.client.clone(),
                        identity,
                        self.state.env.accounts_dir.clone(),
                    );
                    self.shell
                        .tasks
                        .watch(TaskKind::Login, rx, deliver_login, login_done);
                }
                Effect::FetchVersions => {
                    let rx = install::spawn_versions(
                        self.state.env.root.clone(),
                        self.state.env.cache.clone(),
                        self.state.env.source,
                    );
                    // The picker's list and an actual install have separate
                    // kinds: opening the picker must never steal a running
                    // install's events.
                    self.shell
                        .tasks
                        .watch(TaskKind::Versions, rx, deliver_install, install_done);
                }
                Effect::Install { version, loader } => {
                    let rx = install::spawn_install(
                        self.state.env.root.clone(),
                        self.state.env.dependencies.clone(),
                        self.state.env.cache.clone(),
                        self.state.env.source,
                        version,
                        loader,
                    );
                    self.shell
                        .tasks
                        .watch(TaskKind::Install, rx, deliver_install, install_done);
                }
                Effect::Repair { dir } => {
                    let rx = repair::spawn(
                        self.state.env.root.clone(),
                        self.state.env.dependencies.clone(),
                        self.state.env.cache.clone(),
                        self.state.env.source,
                        dir,
                    );
                    self.shell
                        .tasks
                        .watch(TaskKind::Repair, rx, deliver_repair, repair_done);
                }
                Effect::Launch { dir, credentials } => {
                    // A debug session arms exactly one launch: this one, if it
                    // is the next launch after 调试 → 启动并调试 X11 过滤器.
                    let options = self.state.config.launch_options.clone();
                    #[cfg(target_os = "linux")]
                    let options = if self.xfilter_debug_available() {
                        match self.take_xfilter_debug_launch() {
                            Some(debug) => {
                                // The proxy's socket and cookie are mounted into
                                // the sandbox by the helper's display plan, so
                                // this launch keeps the same confinement as an
                                // ordinary one; only the display target differs.
                                let mut options = options;
                                options.debug_xfilter = Some(debug);
                                options
                            }
                            None => options,
                        }
                    } else {
                        // The setting changed between arming and launching:
                        // drop the armed session instead of honouring it.
                        self.chrome.xfilter_debug = None;
                        options
                    };
                    let rx =
                        launch::spawn_game(self.state.env.root.clone(), dir, credentials, options);
                    self.shell
                        .tasks
                        .watch(TaskKind::Game, rx, deliver_game, game_done);
                }
                Effect::FetchJavaList => {
                    let rx = java::spawn_list();
                    self.shell
                        .tasks
                        .watch(TaskKind::JavaList, rx, deliver_java, java_done);
                }
                Effect::PrepareLaunchCommand { dir, credentials } => {
                    let rx = launch::spawn_command(
                        self.state.env.root.clone(),
                        dir,
                        credentials,
                        self.state.config.launch_options.clone(),
                    );
                    self.shell.tasks.watch(
                        TaskKind::LaunchCommand,
                        rx,
                        deliver_command,
                        command_done,
                    );
                }
                Effect::ExportLaunchScript {
                    dir,
                    credentials,
                    path,
                } => {
                    let rx = launch::spawn_script(
                        self.state.env.root.clone(),
                        dir,
                        credentials,
                        self.state.config.launch_options.clone(),
                        path,
                    );
                    self.shell.tasks.watch(
                        TaskKind::LaunchCommand,
                        rx,
                        deliver_script,
                        command_done_script,
                    );
                }
                Effect::InstallTinyRemapper => {
                    let rx = tinyremapper::spawn_install(self.state.env.dependencies.clone());
                    self.shell.tasks.watch(
                        TaskKind::TinyRemapperInstall,
                        rx,
                        deliver_tiny_remapper,
                        tiny_remapper_done,
                    );
                }
                Effect::FetchArthasLatest { proxy } => {
                    let rx = arthas::spawn_latest(proxy);
                    self.shell.tasks.watch(
                        TaskKind::ArthasLatest,
                        rx,
                        deliver_arthas_latest,
                        arthas_latest_done,
                    );
                }
                Effect::InstallArthas { proxy, release } => {
                    let rx =
                        arthas::spawn_install(self.state.env.dependencies.clone(), proxy, release);
                    self.shell.tasks.watch(
                        TaskKind::ArthasInstall,
                        rx,
                        deliver_arthas_install,
                        arthas_install_done,
                    );
                }
                Effect::InstallAria2 { build, proxy } => {
                    let rx =
                        aria2::spawn_install(self.state.env.dependencies.clone(), build, proxy);
                    self.shell
                        .tasks
                        .watch(TaskKind::Aria2Install, rx, deliver_aria2, aria2_done);
                }
                Effect::InstallJava { runtime, urls } => {
                    let rx = java::spawn_install(self.state.env.runtimes.clone(), runtime, urls);
                    self.shell
                        .tasks
                        .watch(TaskKind::JavaInstall, rx, deliver_java, java_done);
                }
                Effect::Sweep(installed) => {
                    // Walking the shared library tree stats thousands of files.
                    let rx = cleanup::spawn(
                        self.state.env.root.clone(),
                        self.state.env.cache.clone(),
                        installed,
                    );
                    self.shell
                        .tasks
                        .watch(TaskKind::Sweep, rx, deliver_sweep, sweep_done);
                }
                Effect::CleanLanguages(installed) => {
                    let rx = cleanup::spawn_language_sweep(self.state.env.root.clone(), installed);
                    self.shell.tasks.watch(
                        TaskKind::Disk,
                        rx,
                        deliver_language_sweep,
                        language_sweep_done,
                    );
                }
                Effect::ClearCache => {
                    let rx = cleanup::spawn_cache_clear(self.paths.cache.clone());
                    self.shell.tasks.watch(
                        TaskKind::Disk,
                        rx,
                        deliver_cache_sweep,
                        cache_sweep_done,
                    );
                }
                Effect::ClearLogs => {
                    let data_root = self
                        .settings
                        .path
                        .parent()
                        .map(std::path::Path::to_path_buf)
                        .unwrap_or_else(|| self.state.env.root.clone());
                    let rx = cleanup::spawn_log_sweep(data_root);
                    self.shell
                        .tasks
                        .watch(TaskKind::Disk, rx, deliver_log_sweep, log_sweep_done);
                }
                Effect::SearchMods {
                    game_version,
                    query,
                } => {
                    let rx = modrinth::spawn_search(game_version, query);
                    self.shell.tasks.watch(
                        TaskKind::ModSearch,
                        rx,
                        deliver_mod_search,
                        mod_search_done,
                    );
                }
                Effect::FetchModVersions {
                    project_id,
                    game_version,
                } => {
                    let rx = modrinth::spawn_versions(project_id, game_version);
                    self.shell.tasks.watch(
                        TaskKind::ModVersions,
                        rx,
                        deliver_mod_versions,
                        mod_versions_done,
                    );
                }
                Effect::InstallMod {
                    version_dir,
                    game_version,
                    version,
                    title,
                } => {
                    // A page switch may have reset the visible state while an
                    // install still runs; never start a second writer over the
                    // same sidecar and mods directory.
                    if self.shell.tasks.running(TaskKind::ModInstall) {
                        self.state.pages.mods.installing = false;
                        self.state.log(t!("gui_runtime_005").to_string());
                        continue;
                    }
                    let rx = modrinth::spawn_install(version_dir, game_version, *version, title);
                    self.shell.tasks.watch(
                        TaskKind::ModInstall,
                        rx,
                        deliver_mod_install,
                        mod_install_done,
                    );
                }
                Effect::RemoveMod {
                    version_dir,
                    filename,
                } => {
                    let rx = modrinth::spawn_remove(version_dir, filename);
                    self.shell.tasks.watch(
                        TaskKind::ModRemove,
                        rx,
                        deliver_mod_remove,
                        mod_remove_done,
                    );
                }
                Effect::SearchModpacks { query } => {
                    let rx = aotium_core::modrinth::spawn_pack_search(query);
                    self.shell.tasks.watch(
                        TaskKind::PackSearch,
                        rx,
                        deliver_pack_search,
                        pack_search_done,
                    );
                }
                Effect::FetchModpackVersions { project_id } => {
                    let rx = aotium_core::modrinth::spawn_pack_versions(project_id);
                    self.shell.tasks.watch(
                        TaskKind::PackVersions,
                        rx,
                        deliver_pack_versions,
                        pack_versions_done,
                    );
                }
                Effect::InstallModpack { version, title } => {
                    if self.shell.tasks.running(TaskKind::PackInstall) {
                        self.state.pages.modpacks.installing = false;
                        self.state.log(t!("gui_runtime_006").to_string());
                        continue;
                    }
                    let rx = aotium_core::modpack::spawn_install_url(
                        self.state.env.root.clone(),
                        self.state.env.dependencies.clone(),
                        self.state.env.cache.clone(),
                        self.state.env.source,
                        self.paths.cache.clone(),
                        *version,
                        title,
                    );
                    self.shell.tasks.watch(
                        TaskKind::PackInstall,
                        rx,
                        deliver_pack_install,
                        install_done,
                    );
                }
                Effect::ImportModpack { path } => {
                    if self.shell.tasks.running(TaskKind::PackInstall) {
                        self.state.pages.modpacks.installing = false;
                        self.state.log(t!("gui_runtime_007").to_string());
                        continue;
                    }
                    let rx = aotium_core::modpack::spawn_install_file(
                        self.state.env.root.clone(),
                        self.state.env.dependencies.clone(),
                        self.state.env.cache.clone(),
                        self.state.env.source,
                        path,
                    );
                    self.shell.tasks.watch(
                        TaskKind::PackInstall,
                        rx,
                        deliver_pack_install,
                        install_done,
                    );
                }
                Effect::ExportModpack { dir, path } => {
                    let rx =
                        aotium_core::modpack::spawn_export(self.state.env.root.clone(), dir, path);
                    self.shell.tasks.watch(
                        TaskKind::PackExport,
                        rx,
                        deliver_pack_export,
                        pack_export_done,
                    );
                }
                Effect::TrainAot { dir, credentials } => {
                    let cancel = self.shell.tasks.stop_flag();
                    let rx = aot::spawn(
                        aot::Training {
                            root: self.state.env.root.clone(),
                            runtimes: self.state.env.runtimes.clone(),
                            options: self.state.config.launch_options.clone(),
                            proxy: self.state.config.settings.github_proxy.clone(),
                            version: dir,
                            credentials,
                        },
                        cancel,
                    );
                    self.shell
                        .tasks
                        .watch(TaskKind::Aot, rx, deliver_aot, aot_done);
                }
            }
        }

        // The details pane wants the selected version's size; walking the tree
        // is I/O, so it happens on a worker and the state machine only caches
        // the answer.
        if !self.shell.tasks.running(TaskKind::Measure) {
            if let Some(dir) = self.state.size_to_measure() {
                let (sender, receiver) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let size = discover::dir_size(&dir);
                    let _ = sender.send((dir, size));
                });
                self.shell
                    .tasks
                    .watch(TaskKind::Measure, receiver, deliver_size, measure_done);
            }
        }

        if self.flush_log() {
            changed = true;
        }
        self.schedule_loading(cx);
        if changed {
            cx.notify();
        }
    }

    /// Map the state machine's stages to presentation phases. Only an empty
    /// first load is gated; a refresh keeps showing the cached rows.
    fn observe_loading(&mut self) -> bool {
        let now = std::time::Instant::now();
        let java = if self.state.pages.java.stage == aotium_core::app::JavaStage::Loading
            && self.state.pages.java.runtimes.is_empty()
        {
            loading::Phase::Loading
        } else if self.state.pages.java.stage == aotium_core::app::JavaStage::Failed {
            loading::Phase::Failed
        } else {
            loading::Phase::Ready
        };
        let versions = if self.state.pages.download.stage
            == aotium_core::app::DownloadStage::LoadingVersions
            && self.state.pages.download.rows.is_empty()
        {
            loading::Phase::Loading
        } else if self.state.pages.download.stage == aotium_core::app::DownloadStage::Failed {
            loading::Phase::Failed
        } else {
            loading::Phase::Ready
        };
        let java_changed = self
            .shell
            .loading
            .observe(loading::LoadingKey::Java, java, now);
        let versions_changed =
            self.shell
                .loading
                .observe(loading::LoadingKey::Versions, versions, now);
        java_changed || versions_changed
    }

    /// Keep one presentation wakeup pending for the next reveal/hold deadline.
    fn schedule_loading(&mut self, _cx: &mut Context<Self>) {
        let Some(deadline) = self.shell.loading.next_wake() else {
            self.shell.loading_wake = None;
            return;
        };
        if self
            .shell
            .loading_wake
            .is_some_and(|scheduled| scheduled <= deadline)
        {
            return;
        }
        self.shell.loading_wake = Some(deadline);
        let after = deadline.saturating_duration_since(std::time::Instant::now());
        self.shell.tasks.schedule(after, |this, cx| {
            this.shell.loading_wake = None;
            this.step(cx);
        });
    }

    pub(crate) fn loading_visible(&self, key: loading::LoadingKey) -> bool {
        self.shell.loading.visible(key)
    }

    /// Repaint, and run whatever the handler just queued.
    ///
    /// Mouse, menu and text-field handlers mutate the state machine directly and
    /// then ask for a frame. The keyboard path goes through `on_key`, which
    /// already steps; everything else must come through here, or the `Effect`
    /// the handler queued (play, seek, start install, open browser…) is never
    /// executed and the UI silently does nothing.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.step(cx);
        cx.notify();
    }

    /// Write `config.toml` when a persisted field changed.
    ///
    /// Theme and account are changed by state-machine actions that do not touch
    /// the disk, so this is the one place every front-end path already goes
    /// through; comparing against the last saved copy keeps a repaint cheap.
    fn persist_settings(&mut self) {
        if self.state.config.settings == self.settings.saved {
            return;
        }
        match aotium_core::settings::save(&self.settings.path, &self.state.config.settings) {
            Ok(()) => self.settings.saved = self.state.config.settings.clone(),
            Err(error) => {
                // Give up on this change instead of retrying every frame; the
                // next edit tries again.
                self.settings.saved = self.state.config.settings.clone();
                self.state
                    .log(t!("gui_runtime_008", error = error).to_string());
            }
        }
    }

    /// Quit without losing the log tail or leaving a training JVM behind.
    ///
    /// The game process is deliberately not killed: a player who closes the
    /// launcher expects the game to keep running.
    pub(crate) fn shutdown(&mut self, cx: &mut Context<Self>) {
        self.shell.tasks.stop();
        self.persist_settings();
        self.flush_log();
        // Dropping the handle closes the file; do it while the window still
        // exists so a failed final write can be logged before the process ends.
        self.shell.log_file = None;
        cx.quit();
    }

    /// Move the log pane's queued lines into `data/logs/aotium.log`.
    ///
    /// Returns true when a write failed, which is the only state change the
    /// caller has to repaint for.
    pub(crate) fn flush_log(&mut self) -> bool {
        if self.state.feed.pending_log.is_empty() {
            return false;
        }
        let lines = std::mem::take(&mut self.state.feed.pending_log);
        let Some(file) = self.shell.log_file.as_mut() else {
            return false;
        };
        match file.write_lines(&lines) {
            Ok(()) => false,
            Err(error) => {
                self.shell.log_file = None;
                eprintln!("{}", t!("gui_runtime_009", error = error));
                self.state
                    .log(t!("gui_runtime_010", error = error).to_string());
                true
            }
        }
    }

    /// The window is up: there is no periodic loop any more. Every wakeup is
    /// either a key event or a worker report pushed in by its bridge.
    pub(crate) fn start(&mut self, cx: &mut Context<Self>) {
        self.shell.tasks.start(cx);
        self.step(cx);
    }
}

// ---- worker reports → state machine ----
//
// `deliver_*` applies one report. `*_done` says whether that report is terminal
// for its worker: the task registry uses it to tell a clean finish (terminal
// report, then the channel closes) from a worker that died silently.

fn session_done(_: &session::SessionEvent) -> bool {
    // Exactly one report per refresh, so any of them ends the worker.
    true
}

fn login_done(event: &LoginEvent) -> bool {
    matches!(event, LoginEvent::Succeeded { .. } | LoginEvent::Failed(_))
}

fn install_done(event: &InstallEvent) -> bool {
    // `Versions` ends the picker's list request; `Finished`/`Failed` end an
    // install. An install never sends `Versions`, so one rule covers both.
    matches!(
        event,
        InstallEvent::Versions(_) | InstallEvent::Finished { .. } | InstallEvent::Failed(_)
    )
}

fn repair_done(event: &repair::Event) -> bool {
    matches!(
        event,
        repair::Event::Finished { .. } | repair::Event::Failed(_)
    )
}

fn java_done(event: &java::Event) -> bool {
    matches!(
        event,
        java::Event::Listed(_) | java::Event::Installed { .. } | java::Event::Failed(_)
    )
}

fn tiny_remapper_done(event: &tinyremapper::Event) -> bool {
    matches!(
        event,
        tinyremapper::Event::Installed { .. } | tinyremapper::Event::Failed(_)
    )
}

fn arthas_install_done(event: &arthas::InstallEvent) -> bool {
    matches!(
        event,
        arthas::InstallEvent::Installed { .. } | arthas::InstallEvent::Failed(_)
    )
}

fn arthas_latest_done(event: &arthas::LatestEvent) -> bool {
    matches!(
        event,
        arthas::LatestEvent::Latest(_) | arthas::LatestEvent::Failed(_)
    )
}

fn aria2_done(event: &aria2::Event) -> bool {
    matches!(
        event,
        aria2::Event::Installed { .. } | aria2::Event::Failed(_)
    )
}

fn sweep_done(_: &cleanup::Sweep) -> bool {
    true
}

fn language_sweep_done(_: &cleanup::LanguageSweep) -> bool {
    true
}

fn cache_sweep_done(_: &cleanup::CacheSweep) -> bool {
    true
}

fn log_sweep_done(_: &cleanup::LogSweep) -> bool {
    true
}

fn aot_done(event: &aot::Event) -> bool {
    matches!(
        event,
        aot::Event::Finished { .. } | aot::Event::Skipped { .. } | aot::Event::Failed { .. }
    )
}

fn mod_search_done(event: &modrinth::SearchEvent) -> bool {
    matches!(
        event,
        modrinth::SearchEvent::Loaded { .. } | modrinth::SearchEvent::Failed(_)
    )
}

fn mod_versions_done(event: &modrinth::VersionsEvent) -> bool {
    matches!(
        event,
        modrinth::VersionsEvent::Loaded { .. } | modrinth::VersionsEvent::Failed(_)
    )
}

fn mod_install_done(event: &modrinth::InstallEvent) -> bool {
    matches!(
        event,
        modrinth::InstallEvent::Finished { .. } | modrinth::InstallEvent::Failed(_)
    )
}

fn mod_remove_done(event: &modrinth::RemoveEvent) -> bool {
    matches!(
        event,
        modrinth::RemoveEvent::Removed { .. } | modrinth::RemoveEvent::Failed(_)
    )
}

fn pack_search_done(event: &aotium_core::modrinth::PackSearchEvent) -> bool {
    matches!(
        event,
        aotium_core::modrinth::PackSearchEvent::Loaded(_)
            | aotium_core::modrinth::PackSearchEvent::Failed(_)
    )
}

fn pack_versions_done(event: &aotium_core::modrinth::PackVersionsEvent) -> bool {
    matches!(
        event,
        aotium_core::modrinth::PackVersionsEvent::Loaded { .. }
            | aotium_core::modrinth::PackVersionsEvent::Failed(_)
    )
}

fn pack_export_done(event: &aotium_core::modpack::ExportEvent) -> bool {
    matches!(
        event,
        aotium_core::modpack::ExportEvent::Finished { .. }
            | aotium_core::modpack::ExportEvent::Failed(_)
    )
}

fn game_done(event: &launch::GameEvent) -> bool {
    matches!(
        event,
        launch::GameEvent::Failed { .. } | launch::GameEvent::Exited { .. }
    )
}

/// The token is a password for as long as it lives, so both outputs say so.
fn token_warning() -> String {
    t!("gui_runtime_011").to_string()
}

/// Copied commands and exported scripts run Java directly, outside the
/// launcher's sandbox. On Linux builds where the sandbox exists, say so in the
/// same warning line as the token warning.
fn output_warning() -> String {
    #[cfg(target_os = "linux")]
    {
        format!("{}; {}", token_warning(), t!("gui_runtime_022"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        token_warning()
    }
}

fn deliver_command(launcher: &mut Launcher, event: launch::CommandEvent) {
    match event {
        launch::CommandEvent::Ready(command) => {
            launcher.state.feed.status = t!("gui_runtime_012").to_string();
            launcher.state.request_ui(UiRequest::Copy {
                text: launch::format_command(&command),
                warning: Some(output_warning()),
            });
        }
        launch::CommandEvent::Failed(reason) => {
            launcher.state.feed.status = t!("gui_runtime_013").to_string();
            launcher
                .state
                .log(t!("gui_runtime_014", reason = reason).to_string());
        }
    }
}

fn deliver_script(launcher: &mut Launcher, event: launch::ScriptEvent) {
    match event {
        launch::ScriptEvent::Ready(path) => {
            launcher.state.feed.status = t!("gui_runtime_015").to_string();
            launcher.state.log(
                t!(
                    "gui_runtime_016",
                    arg1 = path.display(),
                    TOKEN_WARNING = output_warning()
                )
                .to_string(),
            );
        }
        launch::ScriptEvent::Failed(reason) => {
            launcher.state.feed.status = t!("gui_runtime_017").to_string();
            launcher
                .state
                .log(t!("gui_runtime_018", reason = reason).to_string());
        }
    }
}

fn command_done_script(_: &launch::ScriptEvent) -> bool {
    true
}

fn command_done(_: &launch::CommandEvent) -> bool {
    true
}

fn clipboard_done(_: &(Result<String, String>, Option<String>)) -> bool {
    true
}

fn music_done(_: &audio::Event) -> bool {
    // The audio worker lives as long as the window; nothing it reports is final.
    false
}

fn deliver_session(launcher: &mut Launcher, event: session::SessionEvent) {
    // A completed refresh means the session (and the profile it names) is
    // current, so it is the natural moment to re-check the cached skin. Read the
    // file first: applying the event consumes it.
    let refreshed = launcher
        .state
        .refreshing_file()
        .map(|file| file.to_path_buf());
    let ready = matches!(event, session::SessionEvent::Ready { .. });
    launcher.state.handle_session_event(event);
    if ready {
        if let Some(file) = refreshed {
            launcher.chrome.skin.note_session_refresh(file);
        }
    }
}

fn deliver_login(launcher: &mut Launcher, event: LoginEvent) {
    launcher.state.handle_login_event(event);
}

fn deliver_install(launcher: &mut Launcher, event: InstallEvent) {
    launcher.state.handle_install_event(event);
}

fn deliver_repair(launcher: &mut Launcher, event: repair::Event) {
    launcher.state.handle_repair_event(event);
}

fn deliver_java(launcher: &mut Launcher, event: java::Event) {
    launcher.state.handle_java_event(event);
}

fn deliver_tiny_remapper(launcher: &mut Launcher, event: tinyremapper::Event) {
    launcher.state.handle_tiny_remapper_event(event);
}

fn deliver_arthas_install(launcher: &mut Launcher, event: arthas::InstallEvent) {
    launcher.state.handle_arthas_install_event(event);
}

fn deliver_arthas_latest(launcher: &mut Launcher, event: arthas::LatestEvent) {
    launcher.state.handle_arthas_latest_event(event);
}

fn deliver_aria2(launcher: &mut Launcher, event: aria2::Event) {
    launcher.state.handle_aria2_event(event);
}

fn deliver_sweep(launcher: &mut Launcher, sweep: cleanup::Sweep) {
    launcher.state.handle_sweep(sweep);
}

fn deliver_language_sweep(launcher: &mut Launcher, sweep: cleanup::LanguageSweep) {
    launcher
        .state
        .handle_disk_report(cleanup::DiskReport::Languages(sweep));
}

fn deliver_cache_sweep(launcher: &mut Launcher, sweep: cleanup::CacheSweep) {
    launcher
        .state
        .handle_disk_report(cleanup::DiskReport::Cache(sweep));
}

fn deliver_log_sweep(launcher: &mut Launcher, sweep: cleanup::LogSweep) {
    launcher
        .state
        .handle_disk_report(cleanup::DiskReport::Logs(sweep));
}

fn deliver_aot(launcher: &mut Launcher, event: aot::Event) {
    launcher.state.handle_aot_event(event);
}

fn deliver_mod_search(launcher: &mut Launcher, event: modrinth::SearchEvent) {
    launcher.state.handle_mod_search_event(event);
}

fn deliver_mod_versions(launcher: &mut Launcher, event: modrinth::VersionsEvent) {
    launcher.state.handle_mod_versions_event(event);
}

fn deliver_mod_install(launcher: &mut Launcher, event: modrinth::InstallEvent) {
    launcher.state.handle_mod_install_event(event);
}

fn deliver_mod_remove(launcher: &mut Launcher, event: modrinth::RemoveEvent) {
    launcher.state.handle_mod_remove_event(event);
}

fn deliver_pack_search(launcher: &mut Launcher, event: aotium_core::modrinth::PackSearchEvent) {
    launcher.state.handle_pack_search_event(event);
}

fn deliver_pack_versions(launcher: &mut Launcher, event: aotium_core::modrinth::PackVersionsEvent) {
    launcher.state.handle_pack_versions_event(event);
}

fn deliver_pack_install(launcher: &mut Launcher, event: InstallEvent) {
    launcher.state.handle_pack_install_event(event);
}

fn deliver_pack_export(launcher: &mut Launcher, event: aotium_core::modpack::ExportEvent) {
    launcher.state.handle_modpack_export_event(event);
}

fn deliver_game(launcher: &mut Launcher, event: launch::GameEvent) {
    match &event {
        launch::GameEvent::Started { dir, pid } => {
            // A pid is unique while it lives; replacing keeps a retried launch
            // from leaving a stale entry behind.
            launcher
                .chrome
                .running_games
                .retain(|game| game.pid != *pid);
            launcher.chrome.running_games.push(debug::GameRun {
                dir: dir.clone(),
                pid: *pid,
            });
            // The debug filter learns which JVM it is filtering, which is what
            // its log file is named after.
            #[cfg(target_os = "linux")]
            launcher.xfilter_debug_game_started(*pid);
        }
        launch::GameEvent::Exited { pid, .. } => {
            launcher
                .chrome
                .running_games
                .retain(|game| game.pid != *pid);
            #[cfg(target_os = "linux")]
            launcher.finish_xfilter_debug(*pid);
        }
        launch::GameEvent::Failed { .. } => {
            // Nothing was started, so the filter armed for it has no run left.
            #[cfg(target_os = "linux")]
            if launcher
                .chrome
                .xfilter_debug
                .as_ref()
                .is_some_and(|debug| debug.armed)
            {
                launcher.chrome.xfilter_debug = None;
            }
        }
        launch::GameEvent::Note(_) => {}
    }
    launcher.state.handle_game_event(event);
}

fn deliver_clipboard(
    launcher: &mut Launcher,
    (result, warning): (Result<String, String>, Option<String>),
) {
    match result {
        // The warning and the confirmation are one line on purpose: a separate
        // line would print before the copy it is about.
        Ok(tool) => match warning {
            Some(warning) => launcher
                .state
                .log(t!("gui_runtime_019", warning = warning).to_string()),
            None => launcher
                .state
                .log(t!("gui_runtime_020", tool = tool).to_string()),
        },
        Err(error) => launcher.state.log(error),
    }
}

fn deliver_music(launcher: &mut Launcher, event: audio::Event) {
    launcher.state.handle_music_event(event);
}

fn deliver_size(launcher: &mut Launcher, (dir, size): (std::path::PathBuf, u64)) {
    launcher.state.set_measured_size(dir, size);
}

fn measure_done(_: &(std::path::PathBuf, u64)) -> bool {
    true
}

impl Launcher {
    /// Hand one command to the audio worker, starting it on first use.
    ///
    /// A device that cannot be opened, or a worker that has gone away, is
    /// reported through the log rather than failing the click silently.
    fn send_audio(&mut self, command: audio::Command, cx: &mut Context<Self>) {
        if self.views.music.audio.is_none() {
            let (commands, events) = audio::spawn();
            self.shell
                .tasks
                .watch(TaskKind::Music, events, deliver_music, music_done);
            self.views.music.audio = Some(commands);
        }
        let Some(commands) = &self.views.music.audio else {
            return;
        };
        if let Err(error) = commands.send(command) {
            let message = t!("gui_runtime_021", error = error).to_string();
            self.state.log(message);
            self.views.music.audio = None;
            cx.notify();
        }
    }
}
