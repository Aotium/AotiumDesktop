use super::*;

/// The dependencies under 必需品: every one must be present before a launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Essential {
    Java,
    TinyRemapper,
    Aria2,
    #[cfg(target_os = "linux")]
    Gamescope,
}

impl Essential {
    fn label(self) -> String {
        match self {
            Essential::Java => format!("JDK {} EA", crate::java::FEATURE),
            Essential::TinyRemapper => "TinyRemapper".to_string(),
            Essential::Aria2 => "aria2c".to_string(),
            #[cfg(target_os = "linux")]
            Essential::Gamescope => "Gamescope".to_string(),
        }
    }
}

impl App {
    // ---- launching ----

    /// Launch the selected version.
    ///
    /// A signed-in account with a saved file is refreshed first — the refreshed
    /// access token is what the game needs, and the rotated refresh token has to
    /// be written back (see [`crate::session`]). Everything else goes straight to
    /// [`App::start_game`] with offline credentials.
    pub fn request_launch(&mut self) {
        // Training owns the version directory and its `latest.log`; a second
        // game started now would fight the training run over both.
        if self.pages.aot.training.is_some() {
            self.feed.status = t!("core_app_launching_001").to_string();
            self.log(t!("core_app_launching_002").to_string());
            return;
        }
        // A second launch request while the first refresh is still running must not
        // queue another refresh and later start a second game.
        if self.machine.refreshing.is_some() {
            self.feed.status = t!("core_app_launching_003").to_string();
            return;
        }
        let Some(version) = self.selected_version().cloned() else {
            self.log(t!("core_app_launching_004").to_string());
            return;
        };

        // An interrupted install can leave a version directory with no profile.
        // Refuse before refreshing the token: the error would otherwise surface
        // only after a network round-trip, and the raw "No such file" says
        // nothing about what to do.
        if !version.has_profile {
            self.feed.status = t!("core_app_launching_005").to_string();
            self.log(t!("core_app_launching_006", arg1 = version.dir).to_string());
            return;
        }

        if let Some(missing) = self.missing_essential() {
            self.redirect_to_dependencies(missing);
            return;
        }

        // A trained version launches with its cache only when every piece the
        // training run recorded is still on disk. Say which it is before the
        // token refresh, so the log explains a slow first launch either way.
        if let Some(runtimes) = self.config.launch_options.runtimes.clone() {
            let version_dir = self.env.root.join("versions").join(&version.dir);
            match launch::aot_status(&version_dir, &version.dir, &runtimes) {
                Some(Ok(detail)) => {
                    self.log(t!("core_app_launching_007", detail = detail).to_string())
                }
                Some(Err(reason)) => {
                    self.log(t!("core_app_launching_008", reason = reason).to_string());
                }
                None => {}
            }
        }

        match &self.library.account {
            // By file, never by name: the same player may be signed in several
            // times and only the file says which session's tokens get refreshed.
            Account::SignedIn { file, .. } => {
                let file = file.clone();
                self.machine.pending = Some(PendingLaunch::Play);
                self.feed.status = t!("core_app_launching_009").to_string();
                self.log(t!("core_app_launching_010", arg1 = version.dir).to_string());
                self.machine.refreshing = Some(file.clone());
                self.request(Effect::RefreshSession(file));
            }
            // The offline account file has no session, so there is nothing to
            // refresh (and no network round trip before a single-player world).
            Account::Offline { name, .. } => {
                let name = name.clone();
                self.log(t!("core_app_launching_011").to_string());
                self.start_game(launch::Credentials::offline(&name));
            }
            // No account at all: do not invent "Player". Ask which way to sign
            // in instead, so the first launch is never a silently fake identity.
            Account::SignedOut => {
                self.log(t!("core_app_launching_012").to_string());
                self.open_login();
            }
        }
    }

    /// Copy the command line that would launch the selected version.
    ///
    /// No refresh round trip: the command is for debugging, and the token the
    /// credentials already hold is the one the next launch would use anyway.
    /// An expired token is refused instead of copied — it would only get the
    /// player as far as the server list.
    pub fn request_copy_launch_command(&mut self) {
        let Some((dir, credentials)) = self.command_target() else {
            return;
        };
        self.feed.status = t!("core_app_launching_013").to_string();
        self.request(Effect::PrepareLaunchCommand { dir, credentials });
    }

    /// Write the launch command of the selected version to `path`.
    ///
    /// A script is the same data as the clipboard line, only written down: the
    /// player can run it, edit it, or keep it next to the crash they are
    /// chasing. `path` is whatever the desktop's save dialog returned.
    pub fn request_export_launch_script(&mut self, mut path: PathBuf) {
        let Some((dir, credentials)) = self.command_target() else {
            return;
        };
        // A save dialog that was handed only a name returns one without a
        // suffix; the file is useless to a shell that cannot see what it is.
        if path.extension().is_none() {
            path.set_extension(launch::SCRIPT_EXT);
        }
        self.feed.status = t!("core_app_launching_014").to_string();
        self.request(Effect::ExportLaunchScript {
            dir,
            credentials,
            path,
        });
    }

    /// The version and identity a command or a script would use.
    ///
    /// No refresh round trip: both are for debugging, and the token already on
    /// disk is the one the next launch would use anyway. An expired one is
    /// refused instead — it would only get as far as the server list.
    fn command_target(&mut self) -> Option<(String, launch::Credentials)> {
        if self.machine.refreshing.is_some() {
            self.feed.status = t!("core_app_launching_015").to_string();
            return None;
        }
        let Some(version) = self.selected_version().cloned() else {
            self.log(t!("core_app_launching_016").to_string());
            return None;
        };
        if !version.has_profile {
            self.log(t!("core_app_launching_017", arg1 = version.dir).to_string());
            return None;
        }
        match &self.library.account {
            Account::SignedIn { file, .. } => {
                match launch::Credentials::from_account_file_if_fresh(file) {
                    Ok(credentials) => Some((version.dir, credentials)),
                    Err(error) => {
                        self.feed.status = t!("core_app_launching_018").to_string();
                        self.log(t!("core_app_launching_019", error = error).to_string());
                        None
                    }
                }
            }
            Account::Offline { name, .. } => {
                Some((version.dir, launch::Credentials::offline(name)))
            }
            Account::SignedOut => {
                self.log(t!("core_app_launching_020").to_string());
                self.open_login();
                None
            }
        }
    }

    /// The account file whose token refresh is running, if any.
    ///
    /// A refresh is the moment the front-end knows the session (and therefore
    /// the player's profile) is current, so it is also when the cached skin is
    /// worth re-checking. Read it before [`App::handle_session_event`], which
    /// consumes the field.
    pub fn refreshing_file(&self) -> Option<&Path> {
        self.machine.refreshing.as_deref()
    }

    /// Apply the result of the refresh worker.
    pub fn handle_session_event(&mut self, event: SessionEvent) {
        let pending_file = self.machine.refreshing.take();
        let pending = self.machine.pending.take().unwrap_or(PendingLaunch::Play);
        match event {
            SessionEvent::Ready {
                username,
                uuid,
                access_token,
                xuid,
                refreshed,
            } => {
                if refreshed {
                    self.log(t!("core_app_launching_021", username = username).to_string());
                } else {
                    self.log(t!("core_app_launching_022", username = username).to_string());
                }
                // Re-read the account list: the refresh rotated the stored token.
                self.library.accounts = accounts::list(&self.env.accounts_dir);
                let credentials = launch::Credentials {
                    username,
                    uuid,
                    access_token,
                    user_type: "msa".to_string(),
                    xuid,
                };
                match pending {
                    PendingLaunch::Play => self.start_game(credentials),
                    PendingLaunch::TrainAot { dir } => self.begin_aot_training(dir, credentials),
                }
            }
            SessionEvent::NeedsSignIn { username, reason } => {
                self.feed.status = t!("core_app_launching_023").to_string();
                self.log(t!("core_app_launching_024", reason = reason).to_string());
                match pending {
                    PendingLaunch::TrainAot { dir } => {
                        self.log(t!("core_app_launching_025").to_string());
                        let name = if username.is_empty() {
                            "Player".to_string()
                        } else {
                            username
                        };
                        self.begin_aot_training(dir, launch::Credentials::offline(&name));
                    }
                    PendingLaunch::Play => {
                        if !username.is_empty() {
                            self.log(t!("core_app_launching_026").to_string());
                        }
                        self.launch_offline_or_login(username);
                    }
                }
            }
            SessionEvent::Failed { username, reason } => {
                // A network hiccup must not block playing, but only a token that
                // is still valid is a fallback. An expired one would start the
                // game as `msa` and then 401 at the first server join.
                self.log(t!("core_app_launching_027", reason = reason).to_string());
                let fallback = match &pending_file {
                    Some(file) => launch::Credentials::from_account_file_if_fresh(file),
                    None => Err(crate::error::Error::invalid(
                        t!("core_app_launching_028").to_string(),
                    )),
                };
                match fallback {
                    Ok(credentials) => {
                        self.log(t!("core_app_launching_029").to_string());
                        match pending {
                            PendingLaunch::Play => self.start_game(credentials),
                            PendingLaunch::TrainAot { dir } => {
                                self.begin_aot_training(dir, credentials)
                            }
                        }
                    }
                    Err(error) => {
                        self.log(t!("core_app_launching_030", error = error).to_string());
                        match pending {
                            PendingLaunch::TrainAot { dir } => {
                                self.log(t!("core_app_launching_031").to_string());
                                let name = if username.is_empty() {
                                    "Player".to_string()
                                } else {
                                    username
                                };
                                self.begin_aot_training(dir, launch::Credentials::offline(&name));
                            }
                            PendingLaunch::Play => self.launch_offline_or_login(username),
                        }
                    }
                }
            }
        }
    }

    /// Start offline as `name`, or ask for a login when there is no name.
    ///
    /// Used when a session cannot be refreshed: a launch that already has a
    /// player name falls back to offline play, while a nameless one sends the
    /// user back to the identity list instead of launching as a placeholder.
    fn launch_offline_or_login(&mut self, name: String) {
        if name.is_empty() {
            self.log(t!("core_app_launching_032").to_string());
            self.open_login();
        } else {
            self.start_game(launch::Credentials::offline(&name));
        }
    }

    /// The first tool under 必需品 that is still missing, if any.
    fn missing_essential(&self) -> Option<Essential> {
        if self.java_blocked().is_some() {
            return Some(Essential::Java);
        }
        if !self.tiny_remapper_ready() {
            return Some(Essential::TinyRemapper);
        }
        if !self.aria2_ready() {
            return Some(Essential::Aria2);
        }
        #[cfg(target_os = "linux")]
        if !self.gamescope_ready() {
            return Some(Essential::Gamescope);
        }
        None
    }

    /// Send a launch attempt to the dependency page and say what is missing.
    fn redirect_to_dependencies(&mut self, missing: Essential) {
        self.open_java();
        self.feed.status = t!("core_app_launching_052", missing = missing.label()).to_string();
        self.log(self.feed.status.clone());
    }

    /// Ask for the selected version to be launched.
    ///
    /// The expensive part — merging the version chain, picking a Java, running
    /// `java -version` to confirm it, and waiting for the child — happens in
    /// [`launch::spawn_game`] on a worker. This only records what was chosen, so
    /// the front-end never freezes on it.
    pub fn start_game(&mut self, credentials: launch::Credentials) {
        if self.pages.aot.training.is_some() {
            self.feed.status = t!("core_app_launching_033").to_string();
            self.log(t!("core_app_launching_034").to_string());
            return;
        }
        let Some(version) = self.selected_version().cloned() else {
            self.log(t!("core_app_launching_035").to_string());
            return;
        };
        if let Some(missing) = self.missing_essential() {
            self.redirect_to_dependencies(missing);
            return;
        }

        // Say what is about to happen before anything can fail: a launch that
        // dies in `prepare` should still show which session it tried.
        let session = if credentials.user_type == "msa" {
            t!("core_app_launching_036", arg1 = credentials.username).to_string()
        } else {
            t!("core_app_launching_037", arg1 = credentials.username).to_string()
        };
        self.log(
            t!(
                "core_app_launching_038",
                arg1 = version.dir,
                session = session
            )
            .to_string(),
        );
        self.feed.status = t!("core_app_launching_039", arg1 = version.dir).to_string();
        self.request(Effect::Launch {
            dir: version.dir,
            credentials,
        });
    }

    /// Apply what the launch worker reported.
    pub fn handle_game_event(&mut self, event: launch::GameEvent) {
        use launch::GameEvent;
        match event {
            GameEvent::Note(line) => {
                self.log(line);
            }
            GameEvent::Started { dir, pid } => {
                self.feed.status = t!("core_app_launching_040", dir = dir).to_string();
                self.log(t!("core_app_launching_041", pid = pid).to_string());
            }
            GameEvent::Failed { reason } => {
                self.feed.status = t!("core_app_launching_042").to_string();
                self.log(t!("core_app_launching_043", reason = reason).to_string());
            }
            GameEvent::Exited { dir, pid, status } => match status {
                Ok(status) => self.handle_game_exit(&dir, pid, status),
                Err(error) => {
                    self.feed.status = t!("core_app_launching_044", dir = dir).to_string();
                    self.log(t!("core_app_launching_045", error = error).to_string());
                }
            },
        }
    }

    /// Report how a game session ended.
    ///
    /// Sent by [`launch::spawn_game`]'s worker when the child exits, so a crash
    /// 2 seconds in is visible here instead of looking like a launch that worked.
    pub fn handle_game_exit(&mut self, dir: &str, pid: u32, status: std::process::ExitStatus) {
        // The session wrote its own logs, options and saves; the size shown in the
        // details pane is no longer the one that was cached.
        self.machine.size_cache = None;
        match status.code() {
            Some(0) => {
                self.feed.status = t!("core_app_launching_046", dir = dir).to_string();
                self.log(t!("core_app_launching_047", dir = dir, pid = pid).to_string());
            }
            Some(code) => {
                self.feed.status = t!("core_app_launching_048", dir = dir, code = code).to_string();
                self.log(t!("core_app_launching_049", dir = dir, code = code).to_string());
            }
            None => {
                self.feed.status = t!("core_app_launching_050", dir = dir).to_string();
                self.log(t!("core_app_launching_051", dir = dir).to_string());
            }
        }
    }
}
