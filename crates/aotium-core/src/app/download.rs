//! The download picker: the mirror's version list, search/kind filter, loader
//! choice, and the install screen.
//!
//! The state structs and the `App` handlers that drive them live here; `App` in
//! the parent module is still the only state machine, and this module never
//! touches the UI or a thread — it queues [`Effect`]s like every screen.

use super::*;

use serde::{Deserialize, Serialize};

/// The kind-of-release filter above the version list.
///
/// Persisted in `config.toml`, so the spelling of each variant is part of the
/// file format: renaming one would silently reset the picker for existing
/// installations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VersionFilter {
    #[default]
    All,
    Release,
    Snapshot,
    Old,
}

impl VersionFilter {
    pub const ALL: [VersionFilter; 4] = [
        VersionFilter::All,
        VersionFilter::Release,
        VersionFilter::Snapshot,
        VersionFilter::Old,
    ];

    pub fn label(self) -> String {
        match self {
            VersionFilter::All => t!("core_app_download_001").to_string(),
            VersionFilter::Release => t!("core_app_download_002").to_string(),
            VersionFilter::Snapshot => t!("core_app_download_003").to_string(),
            VersionFilter::Old => t!("core_app_download_004").to_string(),
        }
    }

    fn matches(self, kind: crate::version::VersionKind) -> bool {
        use crate::version::VersionKind;
        match self {
            VersionFilter::All => true,
            VersionFilter::Release => kind == VersionKind::Release,
            VersionFilter::Snapshot => kind == VersionKind::Snapshot,
            VersionFilter::Old => kind.is_old(),
        }
    }
}

/// Where the download screen is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStage {
    /// Waiting for the mirror's version list.
    LoadingVersions,
    /// The download engine is missing, so there is no list to show.
    Unavailable,
    Picking,
    Installing,
    Done,
    Failed,
}

/// What every install needs before a version list makes sense.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedOn {
    /// The Java 28 EA JDK is not on disk; nothing installed could start.
    Java,
    /// TinyRemapper is not on disk; the jar cannot be remapped.
    TinyRemapper,
    /// The download engine (`aria2c`) is missing.
    Aria2,
}

/// Why the picker has no list, and where the fix lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// The sentence the page shows.
    pub reason: String,
    /// The dependency page holds the fix for both, but the action differs.
    pub on: BlockedOn,
}

/// What a finished install cost, for the result page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallSummary {
    /// Wall-clock time from the player's confirmation to the finished event.
    pub elapsed: Duration,
    /// Size of every file in the chosen version, from the list.
    pub bytes: u64,
}

impl InstallSummary {
    /// Average over the whole install, in bytes per second.
    pub fn average_bytes_per_sec(&self) -> u64 {
        let seconds = self.elapsed.as_secs_f64();
        if seconds > 0.0 {
            (self.bytes as f64 / seconds) as u64
        } else {
            0
        }
    }

    /// `4.7 秒`, `1 分 23 秒`, `1 小时 2 分`.
    fn elapsed_label(&self) -> String {
        let secs = self.elapsed.as_secs();
        if secs < 60 {
            t!(
                "core_app_download_005",
                arg1 = format!("{:.1}", self.elapsed.as_secs_f64())
            )
            .to_string()
        } else if secs < 3600 {
            t!("core_app_download_006", arg1 = secs / 60, arg2 = secs % 60).to_string()
        } else {
            t!(
                "core_app_download_007",
                arg1 = secs / 3600,
                arg2 = (secs % 3600) / 60
            )
            .to_string()
        }
    }

    /// One line for the result page: time, bytes and average download speed.
    pub fn text(&self) -> String {
        t!(
            "core_app_download_008",
            arg1 = self.elapsed_label(),
            arg2 = crate::discover::human_size(self.bytes),
            arg3 = crate::discover::human_size(self.average_bytes_per_sec())
        )
        .to_string()
    }
}

/// What a finished repair checked and fixed, for the progress page.
#[derive(Debug, Clone, PartialEq)]
pub struct RepairSummary {
    pub version: String,
    pub checked: usize,
    pub repaired: usize,
    pub elapsed: Duration,
}

impl RepairSummary {
    /// One line for the result page.
    pub fn text(&self) -> String {
        t!(
            "core_app_download_009",
            arg1 = self.checked,
            arg2 = self.repaired,
            arg3 = format!("{:.1}", self.elapsed.as_secs_f64())
        )
        .to_string()
    }
}

/// The download picker and the progress screen share this state.
#[derive(Debug)]
pub struct DownloadUi {
    pub stage: DownloadStage,
    /// Every version the mirror listed.
    pub all: Vec<RemoteVersion>,
    /// Indices into [`DownloadUi::all`] that survive the search and kind filter,
    /// in display order. Keeping indices instead of cloned versions means a
    /// keystroke in the search box re-filters without allocating a second copy
    /// of the whole list.
    visible: Vec<usize>,
    /// Folded snapshot families, by key, that are currently opened.
    pub expanded: Vec<String>,
    /// The filtered list laid out as drawn lines (see [`crate::version_tree`]).
    pub rows: Vec<crate::version_tree::Row>,
    /// Search text, matched against the version id.
    pub query: String,
    pub filter: VersionFilter,
    pub picked: usize,
    /// Loaders compatible with the picked version, in [`LOADERS`] order.
    pub loaders: Vec<Loader>,
    pub loader_pick: usize,
    pub error: Option<String>,
    pub installed: Option<(String, Option<String>)>,
    /// When the player confirmed the install; `None` outside a running one.
    pub started: Option<Instant>,
    /// The result shown once the install finishes (time, size, average speed).
    pub summary: Option<InstallSummary>,
    /// The instance being checked and repaired, when the current run is a repair.
    pub repairing: Option<String>,
    /// The result shown once a repair finishes.
    pub repair: Option<RepairSummary>,
    /// Why the page cannot be used at all, when a dependency is missing.
    /// `None` whenever [`DownloadStage::Unavailable`] is not the stage.
    pub blocked: Option<Blocked>,
    fetching: bool,
}

impl Default for DownloadUi {
    fn default() -> Self {
        DownloadUi {
            stage: DownloadStage::LoadingVersions,
            all: Vec::new(),
            visible: Vec::new(),
            expanded: Vec::new(),
            rows: Vec::new(),
            query: String::new(),
            filter: VersionFilter::All,
            picked: 0,
            loaders: vec![Loader::None],
            loader_pick: 0,
            error: None,
            installed: None,
            started: None,
            summary: None,
            repairing: None,
            repair: None,
            blocked: None,
            fetching: false,
        }
    }
}

impl DownloadUi {
    pub fn picked_version(&self) -> Option<&RemoteVersion> {
        self.visible.get(self.picked).map(|&index| &self.all[index])
    }

    /// How many of [`DownloadUi::all`] the current filter lets through.
    pub fn matched(&self) -> usize {
        self.visible.len()
    }

    /// The visible version at `index` (a position in the filtered list).
    pub fn version(&self, index: usize) -> &RemoteVersion {
        &self.all[self.visible[index]]
    }

    /// The filtered list, in display order.
    #[cfg(test)]
    pub fn versions(&self) -> impl Iterator<Item = &RemoteVersion> {
        self.visible.iter().map(|&index| &self.all[index])
    }

    /// The indices behind `DownloadUi::versions`; the tree layout needs both
    /// the list and what it points at.
    #[cfg(test)]
    pub fn visible(&self) -> &[usize] {
        &self.visible
    }

    /// The drawn row the highlight is on.
    ///
    /// `picked` is a version index, and one version can be drawn twice (as the
    /// newest member of an opened group, which is also that group's header). The
    /// child row wins, because that is the line that stands for the version.
    pub fn cursor(&self) -> usize {
        self.rows
            .iter()
            .position(|row| matches!(row.kind, crate::version_tree::RowKind::Version(index) if index == self.picked))
            .or_else(|| self.rows.iter().position(|row| row.anchor() == self.picked))
            .unwrap_or(0)
    }

    /// Re-lay the filtered list out. Folding only happens in the "全部" view with
    /// no search: a search must never hide the version it matched.
    pub fn rebuild_rows(&mut self) {
        let tree = self.filter == VersionFilter::All && self.query.trim().is_empty();
        self.rows = crate::version_tree::build(&self.all, &self.visible, &self.expanded, tree);
    }

    pub fn picked_loader(&self) -> Loader {
        self.loaders
            .get(self.loader_pick)
            .copied()
            .unwrap_or(Loader::None)
    }

    /// Rebuild the visible list from `all`, keeping the picked id when it survives.
    fn apply_filter(&mut self) {
        let keep = self.picked_version().map(|version| version.id.clone());
        let query = self.query.trim().to_lowercase();
        let filter = self.filter;
        // Reuse the allocation and only store indices: no version is cloned, so a
        // keystroke costs a scan, not a full copy of the mirror's list.
        self.visible.clear();
        for (index, version) in self.all.iter().enumerate() {
            if !filter.matches(version.kind) {
                continue;
            }
            if !query.is_empty() && !version.id.to_lowercase().contains(&query) {
                continue;
            }
            self.visible.push(index);
        }

        self.picked = keep
            .and_then(|id| {
                self.visible
                    .iter()
                    .position(|&index| self.all[index].id == id)
            })
            .unwrap_or(0)
            .min(self.visible.len().saturating_sub(1));
        // A new list folds back up: keeping families open across a filter change
        // would leave rows that are no longer on screen opened.
        self.expanded.clear();
        self.rebuild_rows();
        self.refresh_loaders();
    }

    /// Rebuild the loader list for the newly picked version, keeping the choice
    /// when that loader still exists.
    pub fn refresh_loaders(&mut self) {
        let Some(version) = self.picked_version() else {
            self.loaders = vec![Loader::None];
            self.loader_pick = 0;
            return;
        };
        let previous = self.picked_loader();
        self.loaders = LOADERS
            .into_iter()
            .filter(|loader| loader.compatible(&version.id))
            .collect();
        self.loader_pick = self
            .loaders
            .iter()
            .position(|loader| *loader == previous)
            .unwrap_or(0);
    }
}

impl App {
    // ---- download ----

    /// Label for the active download source.
    pub fn source_label(&self) -> String {
        self.env.source.label()
    }

    /// Where the launcher's own Java runtimes live; launching looks there first.
    pub fn set_runtimes(&mut self, runtimes: PathBuf) {
        self.env.runtimes = runtimes.clone();
        self.config.launch_options.runtimes = Some(runtimes);
    }

    /// Switch where downloads come from. Deliberately not persisted: the next
    /// start falls back to the default, so a one-off switch does
    /// not quietly become the new normal.
    pub fn set_source(&mut self, source: crate::install::Source) {
        if self.env.source == source {
            return;
        }
        self.env.source = source;
        self.log(t!("core_app_download_010", arg1 = source.label()).to_string());
        self.feed.status = t!("core_app_download_011", arg1 = source.label()).to_string();
    }

    /// Switch to the other download source.
    pub fn toggle_source(&mut self) {
        self.set_source(self.env.source.next());
    }

    /// Why the download page cannot be used, when a dependency is missing.
    ///
    /// The order is the order of the fix: a JDK to run the game, TinyRemapper
    /// to rewrite the jar, aria2 to move the files. Every reason names the page
    /// the fix is one click away on, because the picker is not a place where
    /// anything can be done about it.
    pub fn download_blocked(&self) -> Option<Blocked> {
        if let Some(blocked) = self.java_blocked() {
            return Some(blocked);
        }
        if let Some(blocked) = self.tiny_remapper_blocked() {
            return Some(blocked);
        }
        if self.aria2_ready() {
            return None;
        }
        Some(Blocked {
            reason: if self.pages.aria2.build.is_some() {
                t!("core_app_download_012", arg1 = crate::aria2::VERSION).to_string()
            } else {
                t!("core_app_download_013").to_string()
            },
            on: BlockedOn::Aria2,
        })
    }

    /// Why no version can be installed yet: the JDK that runs it is missing.
    ///
    /// A JRE of the same feature version does not count. The download brought the
    /// JDK for its tools, and every launch path now insists on one.
    pub fn java_blocked(&self) -> Option<Blocked> {
        if crate::java::installed_runtimes(&self.env.runtimes)
            .iter()
            .any(|runtime| runtime.jdk)
        {
            return None;
        }
        Some(Blocked {
            reason: t!("core_app_download_014", arg1 = crate::java::FEATURE).to_string(),
            on: BlockedOn::Java,
        })
    }

    /// Why no version can be installed yet: the remapping tool is missing.
    ///
    /// A version install has to rewrite every class name before the jar lands on
    /// disk, so without the tool there is nothing to install.
    pub fn tiny_remapper_blocked(&self) -> Option<Blocked> {
        if self.tiny_remapper_ready() {
            return None;
        }
        Some(Blocked {
            reason: t!("core_app_download_015", arg1 = crate::tinyremapper::VERSION).to_string(),
            on: BlockedOn::TinyRemapper,
        })
    }

    /// Open the picker and ask the main loop to fetch the version list.
    /// Show the download page, keeping what it already holds.
    ///
    /// Switching to another page and back must land on the same search, filter,
    /// selection and — if one is running — the same install, so the page is only
    /// initialised when it has nothing to show yet.
    pub fn open_download(&mut self) {
        // An install owns the progress screen and its worker slot. Reopening
        // must not hide it behind a fresh picker.
        if self.machine.install_running {
            self.nav.screen = Screen::Download;
            self.feed.status = t!("core_app_download_016").to_string();
            return;
        }
        // Nothing can be installed without the JDK that runs it or the tool
        // that rewrites it. The picker is closed until both are here, and the
        // click lands on the page whose cards install them — this is the one
        // page with something to do about it.
        if let Some(blocked) = self.java_blocked().or_else(|| self.tiny_remapper_blocked()) {
            self.pages.download.blocked = Some(blocked.clone());
            self.pages.download.stage = DownloadStage::Unavailable;
            self.log(blocked.reason.clone());
            self.open_java();
            self.feed.status = blocked.reason;
            return;
        }
        self.nav.screen = Screen::Download;
        // Every install — and every repair — is one `aria2c` run, so the list
        // without the engine is a picker whose 安装 button cannot work. The page
        // says that instead of offering versions, the same way the Modrinth page
        // refuses an instance that is not Fabric.
        if let Some(blocked) = self.download_blocked() {
            self.pages.download.blocked = Some(blocked.clone());
            self.pages.download.stage = DownloadStage::Unavailable;
            self.feed.status = blocked.reason;
            return;
        }
        self.pages.download.blocked = None;
        // A page blocked earlier keeps its stage; now that the dependency is
        // here it has to return to the list it already holds, or the picker stays
        // hidden behind a stale "Unavailable".
        if self.pages.download.stage == DownloadStage::Unavailable {
            self.pages.download.stage = if self.pages.download.all.is_empty() {
                DownloadStage::LoadingVersions
            } else {
                DownloadStage::Picking
            };
        }
        // Never loaded, or the last fetch failed: the list is what the page is
        // for, so ask for it. A request still in flight is left alone.
        if self.pages.download.all.is_empty() && !self.pages.download.fetching {
            self.pages.download.stage = DownloadStage::LoadingVersions;
            self.pages.download.fetching = true;
            self.request(Effect::FetchVersions);
            self.feed.status = t!("core_app_download_017").to_string();
            self.log(t!("core_app_download_018").to_string());
        }
    }

    pub fn close_download(&mut self) {
        self.nav.screen = Screen::Main;
        // A finished run leaves its result page behind; closing it goes back to
        // the picker. A run still in progress keeps its stage, so coming back
        // shows where it is.
        if matches!(
            self.pages.download.stage,
            DownloadStage::Done | DownloadStage::Failed
        ) {
            self.pages.download.stage = DownloadStage::Picking;
            self.pages.download.installed = None;
            self.pages.download.summary = None;
            self.pages.download.started = None;
            self.pages.download.error = None;
            self.pages.download.repairing = None;
            self.pages.download.repair = None;
        }
    }

    /// A text field changed the search box; re-filter in place.
    pub fn set_download_query(&mut self, query: &str) {
        if self.pages.download.query == query {
            return;
        }
        self.pages.download.query = query.to_string();
        self.pages.download.apply_filter();
    }

    /// Pick a kind filter directly, for a front-end with a row of buttons.
    pub fn set_download_filter(&mut self, filter: VersionFilter) {
        if self.pages.download.filter == filter {
            return;
        }
        self.pages.download.filter = filter;
        // Remember the choice in `config.toml`: the next start opens on the same
        // kind the user left the picker on.
        self.config.settings.download_filter = filter;
        self.pages.download.apply_filter();
        self.feed.status = t!("core_app_download_019", arg1 = filter.label()).to_string();
    }

    /// Open or close the group drawn at `drawn`.
    pub fn toggle_row(&mut self, drawn: usize) {
        self.toggle_group(drawn, None);
    }

    /// Open or close the group drawn at `drawn`; `expand` forces a direction.
    fn toggle_group(&mut self, drawn: usize, expand: Option<bool>) {
        let Some(crate::version_tree::RowKind::Group {
            key,
            first,
            expanded,
            ..
        }) = self
            .pages
            .download
            .rows
            .get(drawn)
            .map(|row| row.kind.clone())
        else {
            return;
        };
        let open = expand.unwrap_or(!expanded);
        self.pages
            .download
            .expanded
            .retain(|open_key| open_key != &key);
        if open {
            self.pages.download.expanded.push(key);
        }
        self.pages.download.picked = first;
        self.pages.download.rebuild_rows();
        self.pages.download.refresh_loaders();
    }

    pub fn start_install(&mut self) {
        if self.machine.install_running {
            self.feed.status = t!("core_app_download_020").to_string();
            return;
        }
        // The picker cannot be reached without the engine, but a front-end (or a
        // stale window) can still press the button on a page that no longer has
        // a working download path.
        if let Some(blocked) = self.download_blocked() {
            self.pages.download.blocked = Some(blocked.clone());
            self.pages.download.stage = DownloadStage::Unavailable;
            self.feed.status = blocked.reason.clone();
            self.log(blocked.reason);
            return;
        }
        let Some(version) = self.pages.download.picked_version().map(|v| v.id.clone()) else {
            return;
        };
        // Rebuild the loader rows for the version actually under the cursor.
        // The picker already does this on every selection, but a stale frame
        // must not install with a loader that is no longer offered for it.
        self.pages.download.refresh_loaders();
        self.pages.download.blocked = None;
        let loader = self.pages.download.picked_loader();
        self.machine.install_running = true;
        self.pages.download.stage = DownloadStage::Installing;
        self.pages.download.installed = None;
        self.pages.download.summary = None;
        self.pages.download.repairing = None;
        self.pages.download.repair = None;
        self.pages.download.started = Some(Instant::now());
        self.pages.download.error = None;
        self.nav.screen = Screen::Download;
        self.feed.status = t!(
            "core_app_download_021",
            version = version,
            arg1 = loader.display_label()
        )
        .to_string();
        self.log(
            t!(
                "core_app_download_022",
                version = version,
                arg1 = loader.display_label()
            )
            .to_string(),
        );
        self.request(Effect::Install { version, loader });
    }

    /// Check one installed instance and repair only the files that are wrong.
    ///
    /// The progress screen is the install page: both runs move files through
    /// aria2 and report per-file lines into the same log. `install_running`
    /// guards the slot they share, so a repair cannot start beside an install.
    pub fn start_repair(&mut self, dir: String) {
        if self.machine.install_running {
            self.feed.status = t!("core_app_download_023").to_string();
            self.log(self.feed.status.clone());
            return;
        }
        if !self
            .library
            .all_versions
            .iter()
            .any(|version| version.dir == dir)
        {
            self.feed.status = t!("core_app_download_024", dir = dir).to_string();
            self.log(self.feed.status.clone());
            return;
        }
        self.machine.install_running = true;
        self.pages.download.stage = DownloadStage::Installing;
        self.pages.download.installed = None;
        self.pages.download.summary = None;
        self.pages.download.repairing = Some(dir.clone());
        self.pages.download.repair = None;
        self.pages.download.started = Some(Instant::now());
        self.pages.download.error = None;
        self.nav.screen = Screen::Download;
        self.feed.status = t!("core_app_download_025", dir = dir).to_string();
        self.log(t!("core_app_download_026", dir = dir).to_string());
        self.request(Effect::Repair { dir });
    }

    /// Apply an event from the repair worker.
    pub fn handle_repair_event(&mut self, event: crate::repair::Event) {
        match event {
            crate::repair::Event::Log(line) => self.log(line),
            crate::repair::Event::Finished {
                version,
                repaired,
                checked,
                seconds,
            } => {
                self.machine.install_running = false;
                let elapsed = self
                    .pages
                    .download
                    .started
                    .take()
                    .map_or(Duration::from_secs_f64(seconds), |started| {
                        started.elapsed()
                    });
                let summary = RepairSummary {
                    version: version.clone(),
                    checked,
                    repaired,
                    elapsed,
                };
                self.pages.download.repair = Some(summary.clone());
                self.pages.download.stage = DownloadStage::Done;
                self.pages.download.error = None;
                self.reload();
                self.feed.status = t!(
                    "core_app_download_027",
                    version = version,
                    arg1 = summary.text()
                )
                .to_string();
                self.log(self.feed.status.clone());
            }
            crate::repair::Event::Failed(message) => {
                self.machine.install_running = false;
                self.pages.download.started = None;
                self.pages.download.repair = None;
                self.pages.download.stage = DownloadStage::Failed;
                self.pages.download.error = Some(message.clone());
                self.feed.status = t!("core_app_download_028").to_string();
                self.log(t!("core_app_download_029", message = message).to_string());
            }
        }
    }

    /// Apply an event from the download worker.
    pub fn handle_install_event(&mut self, event: InstallEvent) {
        match event {
            InstallEvent::Versions(versions) => {
                self.pages.download.fetching = false;
                // A previous list failure is superseded by this answer.
                self.pages.download.error = None;
                // A stale list request must not flip a running install back to
                // the picker or reset its progress.
                if self.machine.install_running {
                    return;
                }
                self.log(t!("core_app_download_030", arg1 = versions.len()).to_string());
                self.pages.download.all = versions;
                self.pages.download.stage = DownloadStage::Picking;
                self.pages.download.apply_filter();
                self.feed.status = t!("core_app_download_031").to_string();
            }
            InstallEvent::Log(line) => {
                // Only the text: `start_install` already moved the stage, and the
                // worker also logs while fetching the *version list* ("Updating
                // BMCLAPI index"), which used to flip the picker into the
                // progress screen for one frame.
                self.log(line);
            }
            InstallEvent::Finished {
                version,
                loader,
                bytes,
            } => {
                self.machine.install_running = false;
                let elapsed = self
                    .pages
                    .download
                    .started
                    .take()
                    .map_or(Duration::ZERO, |started| started.elapsed());
                let summary = InstallSummary { elapsed, bytes };
                let text = summary.text();
                self.pages.download.installed = Some((version.clone(), loader.clone()));
                self.pages.download.summary = Some(summary);
                self.pages.download.stage = DownloadStage::Done;
                self.reload();
                self.log(
                    t!(
                        "core_app_download_032",
                        version = version,
                        arg1 = loader
                            .as_ref()
                            .map_or_else(String::new, |loader| format!(" + {loader}")),
                        text = text
                    )
                    .to_string(),
                );
                self.feed.status =
                    t!("core_app_download_033", version = version, text = text).to_string();
            }
            InstallEvent::Failed(message) => {
                self.pages.download.fetching = false;
                self.machine.install_running = false;
                self.pages.download.started = None;
                self.pages.download.summary = None;
                self.pages.download.stage = DownloadStage::Failed;
                self.pages.download.error = Some(message.clone());
                self.feed.status = t!("core_app_download_034").to_string();
                self.log(t!("core_app_download_035", message = message).to_string());
            }
        }
    }
}
