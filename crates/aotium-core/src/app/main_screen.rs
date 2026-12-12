use super::*;

impl App {
    pub fn new(
        root: impl Into<PathBuf>,
        accounts_dir: impl Into<PathBuf>,
        versions: Vec<LocalVersion>,
        accounts: Vec<SavedAccount>,
    ) -> Self {
        let root = root.into();
        let accounts_dir = accounts_dir.into();
        // `<data>/凭据/账户` → `<data>/依赖/java`.
        let runtimes = crate::paths::runtime_dir_beside(&accounts_dir);
        let dependencies = crate::paths::dependencies_dir_beside(&accounts_dir);
        let mut app = App {
            status: format!("扫描 {}", root.display()),
            root,
            accounts_dir,
            runtimes,
            dependencies,
            all_versions: versions,
            accounts,
            selected: 0,
            log: VecDeque::new(),
            pending_log: Vec::new(),
            account: Account::SignedOut,
            screen: Screen::Main,
            login_return: Screen::Main,
            login: LoginUi::default(),
            accounts_ui: AccountsUi::default(),
            download: DownloadUi::default(),
            effects: Vec::new(),
            ui_requests: Vec::new(),
            refreshing: None,
            pending: None,
            source: crate::install::Source::default(),
            launch_options: launch::Options::default(),
            settings: crate::settings::Settings::default(),
            java: JavaUi::default(),
            aria2: Aria2Ui::default(),
            tiny_remapper: TinyRemapperUi::default(),
            arthas: ArthasUi::default(),
            music: MusicUi::default(),
            mods: ModsUi::default(),
            modpacks: ModpacksUi::default(),
            disk: DiskUi::default(),
            aot: AotProgress::default(),
            uninstall_confirm: None,
            install_running: false,
            cache: None,
            size_cache: None,
        };

        // Callers pass a raw scan; the base-version filter decides what is listed.
        app.clamp_selection();
        app.launch_options.runtimes = Some(app.runtimes.clone());

        // Start from the newest saved account; `restore_account` applies the
        // one recorded in the settings file once the front-end has loaded it.
        if let Some(newest) = app.accounts.last().cloned() {
            app.set_account(Account::from_saved(&newest));
        }
        app.log("Welcome to Aotium Launcher!");
        app
    }

    // ---- main screen ----

    pub fn reload(&mut self) {
        self.refresh_versions();
        self.status = format!("已刷新：{} 个版本", self.all_versions.len());
        self.log(self.status.clone());
    }

    /// Rescan the versions folder, keeping the selected row if it survived.
    ///
    /// The directory name is the stable key: two sessions of the same profile id
    /// cannot exist, but the id inside a JSON is not what the paths use.
    pub(super) fn refresh_versions(&mut self) {
        let keep = self.selected_version().map(|v| v.dir.clone());
        self.uninstall_confirm = None;
        self.size_cache = None;
        self.all_versions = discover::scan(&self.root);
        self.clamp_selection();
        self.selected = keep
            .and_then(|dir| self.all_versions.iter().position(|v| v.dir == dir))
            .unwrap_or(0);
    }
}
