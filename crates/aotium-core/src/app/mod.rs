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

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use std::time::{Duration, Instant};

use crate::accounts::{self, Account as SavedAccount};
use crate::cleanup;
use crate::discover::{self, LocalVersion};
use crate::install::{InstallEvent, Loader, RemoteVersion, LOADERS};
use crate::launch;
use crate::login::{Identity, LoginEvent};
use crate::session::SessionEvent;

/// How many log lines to keep before dropping the oldest.
const LOG_CAPACITY: usize = 500;

/// `12.3 / 49.6 MiB，3.1 MiB/s`, or nothing before the first byte.
///
/// Every card that moves a file shows this line, and they all reported it with
/// their own copy of the same format string.
pub fn progress_text((done, total, speed): (u64, u64, f64)) -> String {
    if total == 0 {
        return String::new();
    }
    format!(
        "{} / {}，{}/s",
        crate::discover::human_size(done),
        crate::discover::human_size(total),
        crate::discover::human_size(speed as u64)
    )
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
    /// Empty `data/缓存`.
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
    pub const fn label(self) -> &'static str {
        match self {
            TaskKind::Versions => "版本列表",
            TaskKind::Install => "安装",
            TaskKind::Repair => "修复",
            TaskKind::Login => "登录",
            TaskKind::Session => "令牌刷新",
            TaskKind::JavaList => "依赖列表",
            TaskKind::JavaInstall => "依赖下载",
            TaskKind::Aria2Install => "aria2 下载",
            TaskKind::TinyRemapperInstall => "TinyRemapper 下载",
            TaskKind::ArthasInstall => "Arthas 下载",
            TaskKind::ArthasLatest => "Arthas 更新检测",
            TaskKind::Sweep => "清理",
            TaskKind::Disk => "磁盘清理",
            TaskKind::Aot => "AOT 训练",
            TaskKind::Game => "游戏进程",
            TaskKind::Clipboard => "剪贴板",
            TaskKind::LaunchCommand => "启动命令",
            TaskKind::Music => "音频",
            TaskKind::Arthas => "Arthas",
            TaskKind::Measure => "目录大小",
            TaskKind::ModSearch => "Modrinth 搜索",
            TaskKind::ModVersions => "Mod 版本",
            TaskKind::ModInstall => "Mod 安装",
            TaskKind::ModRemove => "Mod 移除",
            TaskKind::PackSearch => "整合包搜索",
            TaskKind::PackVersions => "整合包版本",
            TaskKind::PackInstall => "整合包安装",
            TaskKind::PackExport => "整合包导出",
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
            Account::SignedOut => "未登录".to_string(),
            Account::Offline { name, copy, .. } => {
                format!("{name}{}，Offline", accounts::suffix(*copy))
            }
            Account::SignedIn {
                name,
                copy,
                application,
                ..
            } => format!("{name}{}，{application}", accounts::suffix(*copy)),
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
pub use self::java::{JavaStage, JavaUi};
pub use self::login::{LoginStep, LoginUi};
pub use self::modpacks::ModpacksUi;
pub use self::mods::{FabricInstance, ModrinthTab, ModsUi};
pub use self::music::{MusicFocus, MusicKind, MusicUi, PlayOrder};
pub use self::tinyremapper::TinyRemapperUi;

/// The whole application state.
#[derive(Debug)]
pub struct App {
    pub root: PathBuf,
    pub accounts_dir: PathBuf,
    /// `data/依赖/java`: the Java runtimes this launcher downloaded, one
    /// directory per version. Set by `main` from [`crate::paths::Paths`]; the default is
    /// derived from `accounts_dir` so tests and `AOTIUM_DATA` runs stay self-contained.
    pub runtimes: PathBuf,
    /// Every version on disk, including loader bases.
    pub all_versions: Vec<LocalVersion>,
    pub accounts: Vec<SavedAccount>,
    pub selected: usize,
    pub status: String,
    /// Rolling log pane contents, oldest first.
    pub log: VecDeque<String>,
    /// Lines the pane has seen but the log file has not yet. The main loop drains
    /// it into `data/日志/aotium.log`; the state machine never touches the disk for
    /// its own log.
    pub pending_log: Vec<String>,
    pub account: Account,
    pub screen: Screen,
    /// Where the login overlay returns to when it closes.
    login_return: Screen,
    pub login: LoginUi,
    pub accounts_ui: AccountsUi,
    pub download: DownloadUi,
    /// Work the state machine wants the main loop to do. Drained with
    /// [`App::take_effects`]; empty between iterations.
    effects: Vec<Effect>,
    /// Desktop requests, drained with [`App::take_ui_requests`].
    ui_requests: Vec<UiRequest>,
    /// The credential file whose refresh is in flight, kept so a failed refresh
    /// can fall back to the token already on disk.
    refreshing: Option<PathBuf>,
    /// Whether that refresh is for a normal launch or an AOT training run.
    pending: Option<PendingLaunch>,
    /// Where files come from; shown in the picker title.
    pub source: crate::install::Source,
    /// Launch tuning, applied to the next launch.
    pub launch_options: launch::Options,
    /// The persisted defaults (`data/配置.toml`): heap, window size, theme, account,
    /// GitHub proxy. The
    /// main loop writes this back when it changed.
    pub settings: crate::settings::Settings,
    /// The Java picker's state.
    pub java: JavaUi,
    /// `data/依赖`: helper programs the launcher downloaded for itself.
    pub dependencies: PathBuf,
    /// The aria2 card on the dependency page.
    pub aria2: Aria2Ui,
    /// The TinyRemapper card on the dependency page.
    pub tiny_remapper: TinyRemapperUi,
    /// The optional Arthas card on the dependency page.
    pub arthas: ArthasUi,
    /// The music page's state.
    pub music: MusicUi,
    /// The Modrinth page's state.
    pub mods: ModsUi,
    /// The Modrinth modpack page's state.
    pub modpacks: ModpacksUi,
    /// The settings page's disk-cleaning block.
    pub disk: DiskUi,
    /// The AOT training run started from the main page. One at a time: the
    /// training launches a game, and two JVMs fighting over one version
    /// directory is not a state the rest of this code knows how to describe.
    pub aot: AotProgress,
    /// Version id awaiting the uninstall confirmation, cleared by anything else.
    uninstall_confirm: Option<String>,
    /// True from `start_install` until the worker reports Finished/Failed.
    install_running: bool,
    /// MDT's `MDT_HOME` when it lives inside this installation's data directory,
    /// i.e. the download cache a sweep may prune. `None` leaves it alone.
    pub cache: Option<PathBuf>,
    /// Last `dir_size` answer, keyed by the version directory it was measured in.
    size_cache: Option<(PathBuf, u64)>,
}

mod aot_training;
mod launching;
mod main_screen;
mod uninstall;

#[cfg(test)]
mod tests;
