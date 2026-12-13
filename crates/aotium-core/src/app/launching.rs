use super::*;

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
            self.feed.status = "AOT 训练正在进行，结束前不能启动游戏".to_string();
            self.log("AOT 训练正在进行：训练和游戏共用同一个版本目录和日志，等训练结束再启动");
            return;
        }
        // A second launch request while the first refresh is still running must not
        // queue another refresh and later start a second game.
        if self.machine.refreshing.is_some() {
            self.feed.status = "正在刷新登录令牌，请稍候".to_string();
            return;
        }
        let Some(version) = self.selected_version().cloned() else {
            self.log("没有选中的版本");
            return;
        };

        // An interrupted install can leave a version directory with no profile.
        // Refuse before refreshing the token: the error would otherwise surface
        // only after a network round-trip, and the raw "No such file" says
        // nothing about what to do.
        if !version.has_profile {
            self.feed.status = "版本文件不完整".to_string();
            self.log(format!(
                "启动失败：versions/{0}/{0}.json 不存在（安装可能中断），请右键卸载后重新下载",
                version.dir
            ));
            return;
        }

        // A trained version launches with its cache only when every piece the
        // training run recorded is still on disk. Say which it is before the
        // token refresh, so the log explains a slow first launch either way.
        if let Some(runtimes) = self.config.launch_options.runtimes.clone() {
            let version_dir = self.env.root.join("versions").join(&version.dir);
            match launch::aot_status(&version_dir, &version.dir, &runtimes) {
                Some(Ok(detail)) => self.log(format!("AOT 缓存：有效（{detail}）")),
                Some(Err(reason)) => {
                    self.log(format!("AOT 缓存：无效（{reason}），本次不使用"));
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
                self.feed.status = "刷新登录令牌…".to_string();
                self.log(format!("启动前刷新 {} 的令牌", version.dir));
                self.machine.refreshing = Some(file.clone());
                self.request(Effect::RefreshSession(file));
            }
            // The offline account file has no session, so there is nothing to
            // refresh (and no network round trip before a single-player world).
            Account::Offline { name, .. } => {
                let name = name.clone();
                self.log("使用离线身份启动（进服务器会被拒绝）");
                self.start_game(launch::Credentials::offline(&name));
            }
            // No account at all: do not invent "Player". Ask which way to sign
            // in instead, so the first launch is never a silently fake identity.
            Account::SignedOut => {
                self.log("没有账户：先选一种登录方式");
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
        self.feed.status = "正在组装启动命令…".to_string();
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
        self.feed.status = "正在导出启动脚本…".to_string();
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
            self.feed.status = "正在刷新登录令牌，请稍候".to_string();
            return None;
        }
        let Some(version) = self.selected_version().cloned() else {
            self.log("没有选中的版本");
            return None;
        };
        if !version.has_profile {
            self.log(format!(
                "无法组装命令：versions/{0}/{0}.json 不存在（安装可能中断）",
                version.dir
            ));
            return None;
        }
        match &self.library.account {
            Account::SignedIn { file, .. } => {
                match launch::Credentials::from_account_file_if_fresh(file) {
                    Ok(credentials) => Some((version.dir, credentials)),
                    Err(error) => {
                        self.feed.status = "令牌不可用".to_string();
                        self.log(format!(
                            "无法组装命令：{error}；先启动一次游戏或在账户页重新登录"
                        ));
                        None
                    }
                }
            }
            Account::Offline { name, .. } => {
                Some((version.dir, launch::Credentials::offline(name)))
            }
            Account::SignedOut => {
                self.log("没有账户：先选一种登录方式");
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
                    self.log(format!("令牌已刷新并写回凭据（{username}）"));
                } else {
                    self.log(format!("登录状态仍然有效（{username}）"));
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
                self.feed.status = "需要重新登录".to_string();
                self.log(format!("登录已失效（{reason}）"));
                match pending {
                    PendingLaunch::TrainAot { dir } => {
                        self.log("训练改用离线身份：训练期间无法进入正版服务器");
                        let name = if username.is_empty() {
                            "Player".to_string()
                        } else {
                            username
                        };
                        self.begin_aot_training(dir, launch::Credentials::offline(&name));
                    }
                    PendingLaunch::Play => {
                        if !username.is_empty() {
                            self.log("到账户页重新登录；现在用离线身份启动".to_string());
                        }
                        self.launch_offline_or_login(username);
                    }
                }
            }
            SessionEvent::Failed { username, reason } => {
                // A network hiccup must not block playing, but only a token that
                // is still valid is a fallback. An expired one would start the
                // game as `msa` and then 401 at the first server join.
                self.log(format!("刷新失败（{reason}），检查已保存的令牌"));
                let fallback = match &pending_file {
                    Some(file) => launch::Credentials::from_account_file_if_fresh(file),
                    None => Err(crate::error::Error::invalid("没有账户文件")),
                };
                match fallback {
                    Ok(credentials) => {
                        self.log("已保存的令牌仍然有效，直接使用");
                        match pending {
                            PendingLaunch::Play => self.start_game(credentials),
                            PendingLaunch::TrainAot { dir } => {
                                self.begin_aot_training(dir, credentials)
                            }
                        }
                    }
                    Err(error) => {
                        self.log(format!("已保存的令牌不可用：{error}"));
                        match pending {
                            PendingLaunch::TrainAot { dir } => {
                                self.log("训练改用离线身份：训练期间无法进入正版服务器");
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
            self.log("没有可用的玩家名：先选一种登录方式");
            self.open_login();
        } else {
            self.start_game(launch::Credentials::offline(&name));
        }
    }

    /// Ask for the selected version to be launched.
    ///
    /// The expensive part — merging the version chain, picking a Java, running
    /// `java -version` to confirm it, and waiting for the child — happens in
    /// [`launch::spawn_game`] on a worker. This only records what was chosen, so
    /// the front-end never freezes on it.
    pub fn start_game(&mut self, credentials: launch::Credentials) {
        if self.pages.aot.training.is_some() {
            self.feed.status = "AOT 训练正在进行，结束前不能启动游戏".to_string();
            self.log("AOT 训练正在进行，已取消这次启动");
            return;
        }
        let Some(version) = self.selected_version().cloned() else {
            self.log("没有选中的版本");
            return;
        };

        // Say what is about to happen before anything can fail: a launch that
        // dies in `prepare` should still show which session it tried.
        let session = if credentials.user_type == "msa" {
            format!("正版会话（{}）", credentials.username)
        } else {
            format!("离线（{}）", credentials.username)
        };
        self.log(format!("准备启动 {}，{session}", version.dir));
        self.feed.status = format!("正在准备启动 {}…", version.dir);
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
                self.feed.status = format!("已启动 {dir}");
                self.log(format!("游戏进程已启动（pid {pid}）"));
            }
            GameEvent::Failed { reason } => {
                self.feed.status = "启动失败".to_string();
                self.log(format!("启动失败：{reason}"));
            }
            GameEvent::Exited { dir, pid, status } => match status {
                Ok(status) => self.handle_game_exit(&dir, pid, status),
                Err(error) => {
                    self.feed.status = format!("{dir} 的退出状态未知");
                    self.log(format!("无法等待游戏进程：{error}"));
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
                self.feed.status = format!("{dir} 已退出");
                self.log(format!("{dir}（pid {pid}）已退出"));
            }
            Some(code) => {
                self.feed.status = format!("{dir} 异常退出（{code}）");
                self.log(format!(
                    "{dir} 异常退出（退出码 {code}），崩溃日志在 versions/{dir}/logs/latest.log"
                ));
            }
            None => {
                self.feed.status = format!("{dir} 被信号终止");
                self.log(format!(
                    "{dir} 被信号终止，崩溃日志在 versions/{dir}/logs/latest.log"
                ));
            }
        }
    }
}
