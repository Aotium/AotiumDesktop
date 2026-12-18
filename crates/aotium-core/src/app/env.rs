//! The pieces `App` is made of.
//!
//! [`App`] used to be one flat list of forty-odd fields, so every handler had to
//! know where each of them came from. The fields are the same; they are grouped
//! by *why they change* instead:
//!
//! - [`Env`] — paths and the download source. Written once by `main`, read-only
//!   after that. There is one copy, so no two modules can disagree about where
//!   the versions live.
//! - [`Config`] — the preferences that get written back to `config.toml`.
//! - [`Library`] — what a scan of the disk found and which of it is selected.
//! - [`Feed`] — the status line and the log pane, the one place text is appended
//!   to for the user to read.
//! - [`Pages`] — one field per screen, which is how the page handlers were
//!   already split; only the level changed.
//! - [`Nav`] and [`Machine`] — which screen is on top, and the queues and
//!   in-flight flags that belong to no screen in particular.
//!
//! Grouping is not cosmetic: it lets a handler take `&mut self.pages.mods` and
//! `&self.env` at the same time, and it gives each invariant a home (`Nav` knows
//! where the login overlay returns to, `Machine` knows which worker is running).

use std::collections::VecDeque;
use std::path::PathBuf;

use super::{Account, Effect, PendingLaunch, Screen, UiRequest};
use crate::accounts;
use crate::discover::LocalVersion;
use crate::install::Source;
use crate::launch;
use crate::settings::Settings;

/// Where everything lives, and where downloads come from.
///
/// Built once from [`crate::paths::Paths`] (or from two directories in tests) and
/// never written again: a launcher that changes its own data root mid-run has no
/// state the rest of this module can describe.
#[derive(Debug, Clone)]
pub struct Env {
    /// The `.minecraft` tree: `versions/`, `libraries/`, `assets/`.
    pub root: PathBuf,
    /// One JSON per saved account.
    pub accounts_dir: PathBuf,
    /// `data/dependencies/java`: the Java runtimes this launcher downloaded.
    pub runtimes: PathBuf,
    /// `data/dependencies`: helper programs the launcher downloaded for itself.
    pub dependencies: PathBuf,
    /// MDT's cache when it lives inside this installation, i.e. the directory a
    /// sweep may prune. `None` leaves it alone.
    pub cache: Option<PathBuf>,
    /// Where files come from; shown in the picker title.
    pub source: Source,
}

impl Env {
    /// The single production path: everything derived from one [`Paths`].
    pub fn from_paths(paths: &crate::paths::Paths) -> Self {
        Self {
            root: paths.game(),
            accounts_dir: paths.accounts(),
            runtimes: paths.runtimes(),
            dependencies: paths.dependencies(),
            cache: None,
            source: Source::default(),
        }
    }

    /// Tests and callers that only have two directories: everything else is
    /// derived the way `Paths` would.
    pub fn from_dirs(root: impl Into<PathBuf>, accounts_dir: impl Into<PathBuf>) -> Self {
        let accounts_dir = accounts_dir.into();
        Self {
            runtimes: crate::paths::runtime_dir_beside(&accounts_dir),
            dependencies: crate::paths::dependencies_dir_beside(&accounts_dir),
            root: root.into(),
            accounts_dir,
            cache: None,
            source: Source::default(),
        }
    }
}

/// The preferences the launcher writes back to disk.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// `data/config.toml`: heap, window size, theme, account, GitHub proxy.
    pub settings: Settings,
    /// Launch tuning, applied to the next launch.
    pub launch_options: launch::Options,
}

/// What the last scan of the disk found, and which of it is selected.
#[derive(Debug)]
pub struct Library {
    /// Every version on disk, including loader bases.
    pub all_versions: Vec<LocalVersion>,
    pub accounts: Vec<accounts::Account>,
    /// Index into [`Library::all_versions`].
    pub selected: usize,
    /// Who is signed in, for the header.
    pub account: Account,
}

/// The way user-facing text leaves the state machine.
///
/// Every line the user reads goes through here, so the pane, the log file and
/// the status line cannot disagree about what just happened.
#[derive(Debug, Default)]
pub struct Feed {
    /// The one-line status under the toolbar.
    pub status: String,
    /// Rolling log pane contents, oldest first.
    pub log: VecDeque<String>,
    /// Lines the pane has seen but the log file has not yet. The main loop drains
    /// it into `data/logs/aotium.log`; the state machine never touches the disk
    /// for its own log.
    pub pending_log: Vec<String>,
}

impl Feed {
    /// How many lines the pane keeps before dropping the oldest.
    pub(crate) const CAPACITY: usize = 500;

    /// Append one line to the pane and queue it for the log file.
    pub(crate) fn push(&mut self, line: String) {
        if self.log.len() == Self::CAPACITY {
            self.log.pop_front();
        }
        self.pending_log.push(line.clone());
        self.log.push_back(line);
    }
}

/// One field per screen: the state that used to sit directly on [`App`].
#[derive(Debug, Default)]
pub struct Pages {
    pub login: super::LoginUi,
    pub accounts_ui: super::AccountsUi,
    pub download: super::DownloadUi,
    pub java: super::JavaUi,
    pub aria2: super::Aria2Ui,
    #[cfg(target_os = "linux")]
    pub gamescope: super::GamescopeUi,
    pub tiny_remapper: super::TinyRemapperUi,
    pub arthas: super::ArthasUi,
    pub music: super::MusicUi,
    pub mods: super::ModsUi,
    pub modpacks: super::ModpacksUi,
    pub disk: super::DiskUi,
    /// The AOT training run started from the main page. One at a time: the
    /// training launches a game, and two JVMs fighting over one version
    /// directory is not a state the rest of this code knows how to describe.
    pub aot: super::AotProgress,
}

/// Which screen is on top, and where the login overlay returns to.
#[derive(Debug, Clone, Copy)]
pub struct Nav {
    /// The screen being drawn.
    pub screen: Screen,
    /// Where the login overlay returns to when it closes. Private: only
    /// [`Nav::open_login`] may move it, or a cancelled login lands on itself.
    login_return: Screen,
}

impl Default for Nav {
    fn default() -> Self {
        Self {
            screen: Screen::Main,
            login_return: Screen::Main,
        }
    }
}

impl Nav {
    /// Show the login overlay, remembering where it was opened from.
    ///
    /// Asking twice does not overwrite the return point with the overlay itself.
    pub(crate) fn open_login(&mut self) {
        if self.screen != Screen::Login {
            self.login_return = self.screen;
        }
        self.screen = Screen::Login;
    }

    /// Close the login overlay and go back where it came from.
    pub(crate) fn leave_login(&mut self) {
        self.screen = self.login_return;
    }

    /// Whether the overlay is the current screen.
    pub fn is_login(&self) -> bool {
        self.screen == Screen::Login
    }
}

/// Work queued for the main loop, and the one-shot flags around it.
///
/// Everything here is "a worker is doing something" or "the loop owes the state
/// machine a turn", which is why it is not attached to any screen.
#[derive(Debug, Default)]
pub(crate) struct Machine {
    /// Work the state machine wants the main loop to do. Drained with
    /// [`Machine::take_effects`]; empty between iterations.
    effects: Vec<Effect>,
    /// Desktop requests, drained with [`Machine::take_ui_requests`].
    ui_requests: Vec<UiRequest>,
    /// The credential file whose refresh is in flight, kept so a failed refresh
    /// can fall back to the token already on disk.
    pub(crate) refreshing: Option<PathBuf>,
    /// Whether that refresh is for a normal launch or an AOT training run.
    pub(crate) pending: Option<PendingLaunch>,
    /// True from `start_install` until the worker reports Finished/Failed.
    pub(crate) install_running: bool,
    /// Version id awaiting the uninstall confirmation, cleared by anything else.
    pub(crate) uninstall_confirm: Option<String>,
    /// Last `dir_size` answer, keyed by the version directory it was measured in.
    pub(crate) size_cache: Option<(PathBuf, u64)>,
}

impl Machine {
    /// Ask the main loop for a side effect.
    ///
    /// Used by the state machine itself and, for the one request that has to wait
    /// for a busy worker, by the loop to put it back.
    pub(crate) fn request(&mut self, effect: Effect) {
        self.effects.push(effect);
    }

    /// Record a request for the desktop front-end.
    pub(crate) fn request_ui(&mut self, request: UiRequest) {
        self.ui_requests.push(request);
    }

    /// Every desktop request queued since the last drain.
    pub(crate) fn take_ui_requests(&mut self) -> Vec<UiRequest> {
        std::mem::take(&mut self.ui_requests)
    }

    /// The requests queued so far, for tests.
    #[cfg(test)]
    pub(crate) fn ui_requests(&self) -> &[UiRequest] {
        &self.ui_requests
    }

    pub(crate) fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// Read-only view of what is queued, without consuming it, for tests.
    #[cfg(test)]
    pub(crate) fn effects(&self) -> &[Effect] {
        &self.effects
    }
}
