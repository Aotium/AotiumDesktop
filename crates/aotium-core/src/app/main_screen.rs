use super::*;

impl App {
    /// Build the state machine from a scan of the disk.
    ///
    /// Kept as a two-directory entry point so tests and the front-end do not have
    /// to build a [`crate::paths::Paths`] just to describe a fixture; production
    /// goes through [`App::with_env`], which takes the single source of truth.
    pub fn new(
        root: impl Into<PathBuf>,
        accounts_dir: impl Into<PathBuf>,
        versions: Vec<LocalVersion>,
        accounts: Vec<SavedAccount>,
    ) -> Self {
        Self::with_env(Env::from_dirs(root, accounts_dir), versions, accounts)
    }

    /// The production constructor: every path comes from one [`Env`].
    pub fn with_env(env: Env, versions: Vec<LocalVersion>, accounts: Vec<SavedAccount>) -> Self {
        let mut app = App {
            feed: Feed {
                status: t!("core_app_main_screen_001", arg1 = env.root.display()).to_string(),
                ..Feed::default()
            },
            env,
            config: Config::default(),
            library: Library {
                all_versions: versions,
                accounts,
                selected: 0,
                account: Account::SignedOut,
            },
            nav: Nav::default(),
            pages: Pages::default(),
            machine: Machine::default(),
        };

        // Callers pass a raw scan; the base-version filter decides what is listed.
        app.clamp_selection();
        app.config.launch_options.runtimes = Some(app.env.runtimes.clone());

        // Start from the newest saved account; `restore_account` applies the
        // one recorded in the settings file once the front-end has loaded it.
        if let Some(newest) = app.library.accounts.last().cloned() {
            app.set_account(Account::from_saved(&newest));
        }
        app.log(t!("core_app_main_screen_003").to_string());
        app
    }

    // ---- main screen ----

    pub fn reload(&mut self) {
        self.refresh_versions();
        self.feed.status = t!(
            "core_app_main_screen_002",
            arg1 = self.library.all_versions.len()
        )
        .to_string();
        self.log(self.feed.status.clone());
    }

    /// Rescan the versions folder, keeping the selected row if it survived.
    ///
    /// The directory name is the stable key: two sessions of the same profile id
    /// cannot exist, but the id inside a JSON is not what the paths use.
    pub(super) fn refresh_versions(&mut self) {
        let keep = self.selected_version().map(|v| v.dir.clone());
        self.machine.uninstall_confirm = None;
        self.machine.size_cache = None;
        self.library.all_versions = discover::scan(&self.env.root);
        self.clamp_selection();
        self.library.selected = keep
            .and_then(|dir| self.library.all_versions.iter().position(|v| v.dir == dir))
            .unwrap_or(0);
    }
}
