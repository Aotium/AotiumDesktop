//! The login overlay: identity choice, the custom app id screen (a typed id on
//! top of the saved `azure_app_ids.toml` list), the offline name screen, the
//! device-code screen, and the events the login worker reports.

use super::*;

/// Steps of the login overlay.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LoginStep {
    /// Pick the identity.
    #[default]
    Choose,
    /// Custom app id: a typed client id, with the ids from
    /// `azure_app_ids.toml` listed underneath.
    AppId,
    /// Type an offline player name.
    OfflineName,
    /// Waiting for the browser: show the code.
    Waiting { user_code: String, url: String },
    /// Finished, with the account that was written (or the offline name).
    Done { player: String, application: String },
    /// Finished with an error.
    Failed(String),
}

/// The login overlay's own state.
#[derive(Debug, Clone, Default)]
pub struct LoginUi {
    pub step: LoginStep,
    /// 0 = official launcher, 1 = custom app id, 2 = offline.
    pub choice: usize,
    /// Typed client id, only used by [`LoginStep::AppId`].
    pub app_id: String,
    /// The list read from `azure_app_ids.toml`, in file order.
    pub app_ids: Vec<crate::app_ids::AppId>,
    /// Why the list could not be read, if it could not. Shown instead of rows.
    pub app_ids_error: Option<String>,
    /// Selected row in [`LoginUi::app_ids`].
    pub app_id_choice: usize,
    /// Typed offline player name, only used by [`LoginStep::OfflineName`].
    pub offline_name: String,
    /// Allow names that are not valid vanilla usernames (Chinese, spaces, …).
    pub offline_any: bool,
    /// Why the typed offline name was refused, shown under the field.
    pub offline_error: Option<String>,
}

impl LoginUi {
    pub fn identity(&self) -> Option<Identity> {
        match self.step {
            // Both live on the same screen: a typed id wins, and an empty field
            // falls through to the row the cursor is on.
            LoginStep::AppId => {
                let app_id = self.app_id.trim();
                if !app_id.is_empty() {
                    return Some(Identity::Custom {
                        app_id: app_id.to_string(),
                    });
                }
                let entry = self.app_ids.get(self.app_id_choice)?;
                Some(Identity::Saved {
                    name: entry.label().to_string(),
                    app_id: entry.client_id().to_string(),
                })
            }
            _ => match self.choice {
                0 => Some(Identity::Official),
                _ => None,
            },
        }
    }
}

/// Why `name` cannot be used as an offline player name, or `None` when it can.
///
/// Offline mode is the only place a name matters without a server to check it,
/// so the rules are stated here rather than discovered from a crash: vanilla
/// usernames are 3–16 ASCII letters, digits or underscores, and anything else
/// needs the checkbox (Chinese names are popular on single-player worlds and
/// work everywhere the game does not validate the argument).
pub fn offline_name_problem(name: &str, allow_any: bool) -> Option<String> {
    if name.is_empty() {
        return Some(t!("core_app_login_001").to_string());
    }
    if allow_any {
        return None;
    }
    let length = name.chars().count();
    if !(3..=16).contains(&length) {
        return Some(t!("core_app_login_002").to_string());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Some(t!("core_app_login_003").to_string());
    }
    None
}

impl App {
    // ---- login overlay ----

    pub fn open_login(&mut self) {
        // Coming from the account manager must return there, not to the main
        // screen; `Nav::open_login` remembers whichever screen it was opened from.
        self.nav.open_login();
        self.pages.login = LoginUi::default();
        // The saved ids are shown on the custom-app-id screen and are cheap to
        // read, so the list is current the moment that screen opens.
        self.reload_app_ids();
        self.feed.status = t!("core_app_login_004").to_string();
    }

    /// `data/credentials/launchers/azure_app_ids.toml`, derived from the account directory
    /// so tests and `AOTIUM_DATA` runs keep everything inside the same tree.
    pub fn app_ids_path(&self) -> PathBuf {
        match self.env.accounts_dir.parent() {
            Some(credentials) => crate::app_ids::path_under(credentials),
            None => PathBuf::new(),
        }
    }

    /// Read the app-id list into the overlay. The file is re-read every time so
    /// an edit in another window is picked up without restarting the launcher.
    fn reload_app_ids(&mut self) {
        let path = self.app_ids_path();
        self.pages.login.app_id_choice = 0;
        match crate::app_ids::load(&path) {
            Ok(ids) => {
                self.pages.login.app_ids = ids;
                self.pages.login.app_ids_error = None;
            }
            Err(message) => {
                // Not logged here: the screen is built on every open, so a
                // missing file would otherwise fill the log on every open.
                self.pages.login.app_ids.clear();
                self.pages.login.app_ids_error = Some(message);
            }
        }
    }

    /// Open the custom-app-id screen and refresh the list under it.
    pub fn open_app_ids(&mut self) {
        self.reload_app_ids();
        self.pages.login.step = LoginStep::AppId;
        self.pages.login.offline_error = None;
        self.feed.status = t!("core_app_login_005").to_string();
    }

    pub fn close_login(&mut self) {
        self.nav.leave_login();
        if matches!(self.pages.login.step, LoginStep::Waiting { .. }) {
            self.log(t!("core_app_login_006").to_string());
        }
    }

    /// Go back to the identity list from the app-id or offline-name screen.
    pub fn back_to_login_choice(&mut self) {
        self.pages.login.step = LoginStep::Choose;
        self.pages.login.offline_error = None;
        self.feed.status = t!("core_app_login_007").to_string();
    }

    /// Confirm the identity choice on the first screen.
    pub fn confirm_login_choice(&mut self) {
        match self.pages.login.choice {
            1 => self.open_app_ids(),
            2 => {
                self.pages.login.step = LoginStep::OfflineName;
                self.pages.login.offline_error = None;
                self.feed.status = t!("core_app_login_008").to_string();
            }
            _ => {
                if let Some(identity) = self.pages.login.identity() {
                    self.start_login(identity);
                }
            }
        }
    }

    /// A text field changed the custom client id on the login screen.
    pub fn set_login_app_id(&mut self, app_id: &str) {
        self.pages.login.app_id = app_id.to_string();
    }

    /// The OK button on the custom-app-id screen.
    pub fn confirm_login_app_id(&mut self) {
        match self.pages.login.identity() {
            Some(identity) => self.start_login(identity),
            None => {
                self.feed.status = match self.pages.login.app_ids_error.clone() {
                    Some(error) => t!("core_app_login_009", error = error).to_string(),
                    None => t!("core_app_login_010").to_string(),
                };
            }
        }
    }

    /// A text field changed the offline player name on the login screen.
    pub fn set_login_offline_name(&mut self, name: &str) {
        self.pages.login.offline_name = name.to_string();
        self.pages.login.offline_error = None;
    }

    /// The OK button on the offline-name screen.
    pub fn confirm_offline_login(&mut self) {
        self.apply_offline_login();
    }

    /// Flip the "any name" box on the offline screen.
    pub fn toggle_offline_any(&mut self) {
        self.pages.login.offline_any = !self.pages.login.offline_any;
        self.pages.login.offline_error = None;
        self.feed.status = if self.pages.login.offline_any {
            t!("core_app_login_011").to_string()
        } else {
            t!("core_app_login_012").to_string()
        };
    }

    /// Validate the typed offline name, write it as an account file, and make it
    /// the current identity.
    ///
    /// Offline accounts live in `data/credentials/accounts/` like every other one, so they
    /// show up in the account manager and survive a restart. They carry no
    /// session, which is what keeps a launch from trying to refresh one.
    pub fn apply_offline_login(&mut self) {
        let name = self.pages.login.offline_name.trim().to_string();
        if let Some(problem) = offline_name_problem(&name, self.pages.login.offline_any) {
            self.pages.login.offline_error = Some(problem.clone());
            self.feed.status = problem;
            return;
        }
        let (file, copy) = match accounts::save_offline(&self.env.accounts_dir, &name) {
            Ok(saved) => saved,
            Err(error) => {
                let problem = t!("core_app_login_013", error = error).to_string();
                self.pages.login.offline_error = Some(problem.clone());
                self.feed.status = problem.clone();
                self.log(problem);
                return;
            }
        };
        // Re-read instead of appending: the list is what the account manager and
        // the numbered copy are read from.
        self.library.accounts = accounts::list(&self.env.accounts_dir);
        self.set_account(Account::Offline {
            name: name.clone(),
            copy,
            file: file.clone(),
        });
        self.pages.login.step = LoginStep::Done {
            player: name.clone(),
            application: "Offline".to_string(),
        };
        self.feed.status = t!("core_app_login_014", name = name).to_string();
        self.log(t!("core_app_login_015", name = name).to_string());
        self.log(t!("core_app_login_016", arg1 = file.display()).to_string());
        if let Some(index) = self
            .library
            .accounts
            .iter()
            .position(|account| account.file == file)
        {
            self.pages.accounts_ui.selected = index;
        }
    }

    /// Start a login as the saved id at `index`, for a front-end with the row.
    pub fn start_saved_app_id(&mut self, index: usize) {
        let Some(entry) = self.pages.login.app_ids.get(index) else {
            return;
        };
        let identity = Identity::Saved {
            name: entry.label().to_string(),
            app_id: entry.client_id().to_string(),
        };
        self.pages.login.app_id_choice = index;
        self.start_login(identity);
    }

    /// Freeze the overlay and ask the main loop for a login thread.
    pub fn start_login(&mut self, identity: Identity) {
        let label = identity.label();
        // Empty fields are the "asking Microsoft" placeholder: the Waiting
        // screen must not offer to copy or open a string that is not a code.
        self.pages.login.step = LoginStep::Waiting {
            user_code: String::new(),
            url: String::new(),
        };
        self.feed.status = t!("core_app_login_017", label = label).to_string();
        self.log(t!("core_app_login_018", label = label).to_string());
        self.request(Effect::Login(identity));
    }

    /// Apply an event from the login thread.
    pub fn handle_login_event(&mut self, event: LoginEvent) {
        match event {
            LoginEvent::DeviceCode { user_code, url } => {
                self.log(t!("core_app_login_019", url = url, user_code = user_code).to_string());
                self.pages.login.step = LoginStep::Waiting { user_code, url };
            }
            LoginEvent::Succeeded {
                player_name,
                application,
                file,
            } => {
                // Re-read the directory instead of appending, so the list matches
                // disk: it is what tells us which numbered copy this session got.
                self.library.accounts = accounts::list(&self.env.accounts_dir);
                let saved = self
                    .library
                    .accounts
                    .iter()
                    .position(|account| account.file == file)
                    .map(|index| (index, self.library.accounts[index].clone()));
                let shown = match &saved {
                    Some((_, saved)) => saved.name(),
                    None => player_name.clone(),
                };
                self.set_account(Account::SignedIn {
                    name: player_name.clone(),
                    copy: saved.as_ref().map_or(0, |(_, saved)| saved.copy),
                    application: application.clone(),
                    file: file.clone(),
                });
                self.pages.login.step = LoginStep::Done {
                    player: shown.clone(),
                    application: application.clone(),
                };
                self.feed.status = t!("core_app_login_020", shown = shown).to_string();
                self.log(
                    t!(
                        "core_app_login_021",
                        shown = shown,
                        application = application
                    )
                    .to_string(),
                );
                self.log(t!("core_app_login_022", arg1 = file.display()).to_string());
                if let Some((index, _)) = saved {
                    self.pages.accounts_ui.selected = index;
                }
            }
            LoginEvent::Failed(message) => {
                self.feed.status = t!("core_app_login_023").to_string();
                self.log(t!("core_app_login_024", message = message).to_string());
                self.pages.login.step = LoginStep::Failed(message);
            }
        }
    }
}
