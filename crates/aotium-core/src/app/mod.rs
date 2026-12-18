//! Screen state and event handling.
//!
//! No UI code lives here: everything that needs a thread, a process, the network
//! or a long disk walk is queued as an [`Effect`] for the front-end. That is what
//! keeps every screen transition testable without a window.
//!
//! This module owns the shared state ([`App`], [`Screen`], [`Effect`]) and the
//! main screen. Each full-screen flow owns its state and handlers next door:
//! `download`, `java`, `login` and `account_manager`. The child modules are
//! descendants of this one, so they can reach `App`'s private fields without the
//! fields being opened to the crate.
//!
//! [`App`] itself is grouped rather than flat: see [`env`] for the six groups and
//! why they are the ones they are.

use std::path::{Path, PathBuf};

use std::time::{Duration, Instant};

use crate::accounts::{self, Account as SavedAccount};
use crate::cleanup;
use crate::discover::{self, LocalVersion};
use crate::install::{InstallEvent, Loader, RemoteVersion, LOADERS};
use crate::launch;
use crate::login::{Identity, LoginEvent};
use crate::session::SessionEvent;

/// `12.3 / 49.6 MiB，3.1 MiB/s`, or nothing before the first byte.
///
/// Every card that moves a file shows this line, and they all reported it with
/// their own copy of the same format string.
pub fn progress_text((done, total, speed): (u64, u64, f64)) -> String {
    if total == 0 {
        return String::new();
    }
    t!(
        "core_app_mod_001",
        arg1 = crate::discover::human_size(done),
        arg2 = crate::discover::human_size(total),
        arg3 = crate::discover::human_size(speed as u64)
    )
    .to_string()
}

/// How far a `(done, total, speed)` report has got, as a 0..=1 fraction.
///
/// The cards size their progress bar with this; the JDK download reports the
/// same triple without being a [`Dependency`].
pub fn fraction((done, total, _speed): (u64, u64, f64)) -> f32 {
    if total > 0 {
        done as f32 / total as f32
    } else {
        0.0
    }
}

/// What one downloaded dependency shows on its card.
///
/// aria2c, TinyRemapper and Arthas differ in how they detect an installed build
/// and what they install, not in what the card draws: a version, a path, a
/// running download with its numbers, and the last result. That shared half is
/// this struct; the per-card fields stay in [`Aria2Ui`], [`TinyRemapperUi`] and
/// [`ArthasUi`].
#[derive(Debug, Clone, Default)]
pub struct Dependency {
    /// The version whatever is on disk reports, when there is something there.
    pub installed: Option<String>,
    /// Where that build lives.
    pub path: Option<PathBuf>,
    /// Bytes done, bytes total, and the average speed.
    pub progress: (u64, u64, f64),
    /// A download is in flight.
    pub downloading: bool,
    /// The last download's result, for the card.
    pub message: Option<String>,
}

impl Dependency {
    /// The progress line, or nothing before the first byte.
    pub fn progress_text(&self) -> String {
        progress_text(self.progress)
    }

    /// How far the transfer has got, as a 0..=1 fraction.
    pub fn fraction(&self) -> f32 {
        fraction(self.progress)
    }

    /// Start a download: clear the last result and the bar.
    pub(crate) fn begin(&mut self) {
        self.downloading = true;
        self.progress = (0, 0, 0.0);
        self.message = None;
    }

    /// Record a finished install.
    pub(crate) fn mark_installed(&mut self, version: String, path: PathBuf) {
        self.downloading = false;
        self.progress = (0, 0, 0.0);
        self.installed = Some(version);
        self.path = Some(path);
    }

    /// Record a failure and keep the message for the card.
    pub(crate) fn mark_failed(&mut self, message: String) {
        self.downloading = false;
        self.progress = (0, 0, 0.0);
        self.message = Some(message);
    }
}

/// Which layer is on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Main,
    Login,
    Accounts,
    /// Version + loader picker.
    Download,
    /// The Java runtime picker.
    Java,
    /// Discs and background music read straight from an installed version.
    Music,
    /// Modrinth: Fabric mods or modpacks.
    Mods,
    /// Preferences the launcher keeps about itself.
    Settings,
}

/// Launcher work the state machine wants performed.
///
/// Everything that needs a thread, a process, the network, or a long disk walk is
/// expressed as an [`Effect`] instead of a loose `pending_*` field: the state
/// machine records the intent, and the main loop is the only place that knows
/// how to execute it. Desktop-only actions (clipboard, browser, audio device)
/// are [`UiRequest`]s, not effects.
#[derive(Debug)]
pub enum Effect {
    /// Start the device-code login for this identity.
    Login(Identity),
    /// Fetch the mirror's version list for the download picker.
    FetchVersions,
    /// Install one version, optionally with a loader.
    Install { version: String, loader: Loader },
    /// Check one installed version and download only the files that are wrong.
    Repair { dir: String },
    /// Refresh the saved session in this credential file before launching.
    RefreshSession(PathBuf),
    /// Ask Adoptium for the latest Java 28 EA JDK.
    FetchJavaList,
    /// Download one Java runtime from the first URL that works.
    InstallJava {
        runtime: crate::java::Runtime,
        urls: Vec<String>,
    },
    /// Download the pinned aria2 binary for this platform.
    InstallAria2 {
        build: crate::aria2::Build,
        proxy: String,
    },
    /// Download the pinned gamescope AppImage for this Linux architecture.
    #[cfg(target_os = "linux")]
    InstallGamescope {
        build: crate::gamescope::Build,
        proxy: String,
    },
    /// Download the pinned TinyRemapper jar from Fabric's Maven.
    InstallTinyRemapper,
    /// Read the newest Aotium/Arthas `release.json`, through this proxy.
    FetchArthasLatest { proxy: String },
    /// Download and unpack one Arthas release, through this proxy.
    InstallArthas {
        proxy: String,
        release: crate::arthas::Release,
    },
    /// Reclaim shared libraries/assets no remaining version references.
    Sweep(Vec<String>),
    /// Delete language objects no installed instance selects.
    CleanLanguages(Vec<String>),
    /// Empty `data/cache`.
    ClearCache,
    /// Delete logs, crash reports and hs_err files under the data root.
    ClearLogs,
    /// Prepare and start one version, and wait for it, on a worker thread.
    Launch {
        dir: String,
        credentials: launch::Credentials,
    },
    /// Assemble the launch command for the clipboard, without launching.
    PrepareLaunchCommand {
        dir: String,
        credentials: launch::Credentials,
    },
    /// Write the same command to `path` as a runnable script.
    ExportLaunchScript {
        dir: String,
        credentials: launch::Credentials,
        path: PathBuf,
    },
    /// Train the AOT cache for the vanilla version the player asked for.
    TrainAot {
        dir: String,
        /// The identity to launch the training game with. A real session can
        /// join online servers while it plays; offline credentials cannot.
        credentials: launch::Credentials,
    },
    /// Search Modrinth for Fabric mods matching one game version.
    SearchMods { game_version: String, query: String },
    /// Read one Modrinth project's versions for this game version.
    FetchModVersions {
        project_id: String,
        game_version: String,
    },
    /// Install one chosen version plus its required dependencies.
    InstallMod {
        version_dir: PathBuf,
        game_version: String,
        version: Box<crate::modrinth::Version>,
        title: String,
    },
    /// Remove one launcher-owned jar from an instance.
    RemoveMod {
        version_dir: PathBuf,
        filename: String,
    },
    /// Search Modrinth for Fabric modpacks.
    SearchModpacks { query: String },
    /// Read one Fabric modpack project's versions.
    FetchModpackVersions { project_id: String },
    /// Download and install one chosen modpack version.
    InstallModpack {
        version: Box<crate::modrinth::Version>,
        title: String,
    },
    /// Install a local `.mrpack`.
    ImportModpack { path: PathBuf },
    /// Export the selected instance as a `.mrpack`.
    ExportModpack { dir: String, path: PathBuf },
}

/// Something only the window can do: the clipboard, the browser, the audio
/// device.
///
/// These are not [`Effect`]s. An effect starts work the state machine owns and
/// whose reports come back to it; a UI request hands a value to a desktop tool
/// the state machine cannot reach, and nothing reports back. Keeping them apart
/// means the effect queue stays a description of launcher work, and a headless
/// front-end can implement every effect while ignoring these.
#[derive(Debug, Clone, PartialEq)]
pub enum UiRequest {
    /// Put `text` on the clipboard. `warning` is folded into the one log line
    /// the copy reports, because a separate line would arrive before the copy
    /// it describes.
    Copy {
        text: String,
        warning: Option<String>,
    },
    OpenBrowser(String),
    /// Show a directory in the desktop's file manager.
    OpenFolder(PathBuf),
    Audio(crate::audio::Command),
}

/// What an in-flight token refresh is preparing.
#[derive(Debug, Clone)]
enum PendingLaunch {
    Play,
    TrainAot { dir: String },
}

/// The AOT training run the player started from the version list.
///
/// Training is voluntary: a cache makes a vanilla launch load its classes from
/// a mapped archive instead of thousands of jar entries, but it costs the size
/// of the archive and has to be redone after a Java upgrade, so the player
/// decides when to pay for it.
#[derive(Debug, Default)]
pub struct AotProgress {
    /// The version being trained, if a run is in flight.
    pub training: Option<String>,
    /// Classes loaded so far, and how many the classpath has in total.
    pub loaded: usize,
    pub total: usize,
    /// The game is up and only the player can end the run: the status line keeps
    /// asking them to quit when they are done, instead of counting classes.
    pub playing: bool,
    /// The game is gone and the JVM is assembling the cache.
    pub assembling: bool,
    /// The last run's result, for the status line.
    pub note: Option<String>,
}

impl AotProgress {
    /// Forget the previous run's numbers, keeping which version is tracked.
    fn reset(&mut self) {
        self.loaded = 0;
        self.total = 0;
        self.playing = false;
        self.assembling = false;
        self.note = None;
    }
}

/// Which background worker a report belongs to.
///
/// Every worker sends a final event on every path (success, failure, skip), so a
/// channel that closes without one means the thread panicked or returned early.
/// Naming the worker lets the state machine say which flow died instead of
/// leaving the UI on a stale status forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    /// The picker's version list.
    Versions,
    /// One version install (and the loader it carries).
    Install,
    /// One installed version being checked and repaired.
    Repair,
    /// The device-code login flow.
    Login,
    /// A token refresh before launch.
    Session,
    /// Adoptium's runtime list.
    JavaList,
    /// One runtime download.
    JavaInstall,
    /// The aria2 binary download.
    Aria2Install,
    /// The gamescope AppImage download.
    #[cfg(target_os = "linux")]
    GamescopeInstall,
    /// The TinyRemapper jar download.
    TinyRemapperInstall,
    /// The optional Arthas archive download.
    ArthasInstall,
    /// The newest Aotium/Arthas release manifest.
    ArthasLatest,
    /// Reclaiming unreferenced files after an uninstall.
    Sweep,
    /// The settings page's language sweep or cache clear.
    Disk,
    /// AOT cache training started from the version list.
    Aot,
    /// A launched game process, until it exits.
    Game,
    /// A clipboard write.
    Clipboard,
    /// Assembling a launch command for the clipboard.
    LaunchCommand,
    /// The audio worker, which never reports a terminal event.
    Music,
    /// Attaching Arthas to a running game.
    Arthas,
    /// Walking one version directory to report its size.
    Measure,
    /// Modrinth search request.
    ModSearch,
    /// One Modrinth project's version list.
    ModVersions,
    /// One Modrinth mod (and its dependencies) being installed.
    ModInstall,
    /// Removing one launcher-owned mod jar.
    ModRemove,
    /// Modrinth modpack search.
    PackSearch,
    /// One modpack project's version list.
    PackVersions,
    /// One modpack being installed from Modrinth or a local file.
    PackInstall,
    /// Exporting an instance as a `.mrpack`.
    PackExport,
}

impl TaskKind {
    /// User-facing name, used in the log and the status line.
    pub fn label(self) -> String {
        match self {
            TaskKind::Versions => t!("core_app_mod_002").to_string(),
            TaskKind::Install => t!("core_app_mod_003").to_string(),
            TaskKind::Repair => t!("core_app_mod_004").to_string(),
            TaskKind::Login => t!("core_app_mod_005").to_string(),
            TaskKind::Session => t!("core_app_mod_006").to_string(),
            TaskKind::JavaList => t!("core_app_mod_007").to_string(),
            TaskKind::JavaInstall => t!("core_app_mod_008").to_string(),
            TaskKind::Aria2Install => t!("core_app_mod_009").to_string(),
            #[cfg(target_os = "linux")]
            TaskKind::GamescopeInstall => t!("core_app_mod_032").to_string(),
            TaskKind::TinyRemapperInstall => t!("core_app_mod_010").to_string(),
            TaskKind::ArthasInstall => t!("core_app_mod_011").to_string(),
            TaskKind::ArthasLatest => t!("core_app_mod_012").to_string(),
            TaskKind::Sweep => t!("core_app_mod_013").to_string(),
            TaskKind::Disk => t!("core_app_mod_014").to_string(),
            TaskKind::Aot => t!("core_app_mod_015").to_string(),
            TaskKind::Game => t!("core_app_mod_016").to_string(),
            TaskKind::Clipboard => t!("core_app_mod_017").to_string(),
            TaskKind::LaunchCommand => t!("core_app_mod_018").to_string(),
            TaskKind::Music => t!("core_app_mod_019").to_string(),
            TaskKind::Arthas => "Arthas".to_string(),
            TaskKind::Measure => t!("core_app_mod_020").to_string(),
            TaskKind::ModSearch => t!("core_app_mod_021").to_string(),
            TaskKind::ModVersions => t!("core_app_mod_022").to_string(),
            TaskKind::ModInstall => t!("core_app_mod_023").to_string(),
            TaskKind::ModRemove => t!("core_app_mod_024").to_string(),
            TaskKind::PackSearch => t!("core_app_mod_025").to_string(),
            TaskKind::PackVersions => t!("core_app_mod_026").to_string(),
            TaskKind::PackInstall => t!("core_app_mod_027").to_string(),
            TaskKind::PackExport => t!("core_app_mod_028").to_string(),
        }
    }
}

/// Who is signed in, for the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Account {
    SignedOut,
    /// A name stored by the login overlay: an account file with no session, so
    /// the game starts offline and only single player works.
    Offline {
        name: String,
        copy: u32,
        file: PathBuf,
    },
    /// A saved account: player name, which numbered session of that player it is,
    /// the identity that issued it, and the file holding it.
    ///
    /// The file is the identity: two sessions of the same player are told apart
    /// by nothing else, so no lookup may be done by name alone.
    SignedIn {
        name: String,
        copy: u32,
        application: String,
        file: PathBuf,
    },
}

impl Account {
    /// `Steve (1)，官方启动器` — the number is [`crate::accounts::suffix`].
    pub fn label(&self) -> String {
        match self {
            Account::SignedOut => t!("core_app_mod_029").to_string(),
            Account::Offline { name, copy, .. } => t!(
                "core_app_mod_030",
                name = name,
                arg1 = accounts::suffix(*copy)
            )
            .to_string(),
            Account::SignedIn {
                name,
                copy,
                application,
                ..
            } => t!(
                "core_app_mod_031",
                name = name,
                arg1 = accounts::suffix(*copy),
                application = application
            )
            .to_string(),
        }
    }

    /// The account file behind this identity, if any. Both a session and an
    /// offline account have one; only [`Account::SignedOut`] has nothing.
    pub fn file(&self) -> Option<&Path> {
        match self {
            Account::SignedOut => None,
            Account::SignedIn { file, .. } | Account::Offline { file, .. } => Some(file),
        }
    }

    /// The identity behind one account file.
    ///
    /// The file says which kind it is: an offline account has no session, so it
    /// must never be treated as one (a refresh would fail with "no token").
    pub fn from_saved(account: &accounts::Account) -> Account {
        if account.offline {
            Account::Offline {
                name: account.player_name.clone(),
                copy: account.copy,
                file: account.file.clone(),
            }
        } else {
            Account::SignedIn {
                name: account.player_name.clone(),
                copy: account.copy,
                application: account.application.clone(),
                file: account.file.clone(),
            }
        }
    }
}

mod account_manager;
mod aria2;
mod arthas;
mod browse;
mod disk;
mod download;
#[cfg(target_os = "linux")]
mod gamescope;
mod java;
mod login;
mod modpacks;
mod mods;
mod music;
mod tinyremapper;

pub use self::account_manager::AccountsUi;
pub use self::aria2::Aria2Ui;
pub use self::arthas::ArthasUi;
pub use self::browse::ModrinthList;
pub use self::disk::DiskUi;
pub use self::download::{
    Blocked, BlockedOn, DownloadStage, DownloadUi, InstallSummary, RepairSummary, VersionFilter,
};
#[cfg(target_os = "linux")]
pub use self::gamescope::GamescopeUi;
pub use self::java::{JavaStage, JavaUi};
pub use self::login::{LoginStep, LoginUi};
pub use self::modpacks::ModpacksUi;
pub use self::mods::{FabricInstance, ModrinthTab, ModsUi};
pub use self::music::{MusicFocus, MusicKind, MusicUi, PlayOrder};
pub use self::tinyremapper::TinyRemapperUi;

use self::env::Machine;
pub use self::env::{Config, Env, Feed, Library, Nav, Pages};

/// The whole application state.
///
/// Seven fields, one per reason the state changes. The screen-specific half
/// lives in [`Pages`], the queues in [`Machine`], and the paths in [`Env`], so a
/// handler can borrow its own page mutably next to the environment list it only
/// reads. See [`crate::app::env`] for what each group owns.
#[derive(Debug)]
pub struct App {
    /// Paths and download source. Read-only after construction.
    pub env: Env,
    /// Preferences that get written back to `config.toml`.
    pub config: Config,
    /// What the last scan found, and which row is selected.
    pub library: Library,
    /// The status line and the log pane.
    pub feed: Feed,
    /// Which screen is on top.
    pub nav: Nav,
    /// One field per screen.
    pub pages: Pages,
    /// Queued work and in-flight flags.
    machine: Machine,
}

mod aot_training;
mod env;
mod launching;
mod main_screen;
mod uninstall;

#[cfg(test)]
mod tests;
