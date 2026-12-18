//! The Java runtime picker: the one runtime this launcher offers (the Java 28 EA
//! JDK) and its minor-version updates. The GitHub proxy is a global setting.

use super::*;

/// What the Java picker is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JavaStage {
    /// Waiting for Adoptium's answers.
    Loading,
    /// The runtimes are listed and one can be picked.
    Picking,
    /// A runtime is downloading.
    Downloading,
    /// The last download finished.
    Done,
    /// The last download failed.
    Failed,
}

/// The Java runtime picker's own state.
#[derive(Debug, Clone)]
pub struct JavaUi {
    pub stage: JavaStage,
    /// The runtime the picker offers (Java 28 EA, always one row).
    pub runtimes: Vec<crate::java::Runtime>,
    pub selected: usize,
    /// Bytes done, bytes total, and a smoothed speed.
    pub progress: (u64, u64, f64),
    /// Runtimes already on disk, newest first.
    pub installed: Vec<crate::java::Installed>,
    /// The download that is running (or just finished).
    pub current: Option<u32>,
    pub message: Option<String>,
    /// An update batch is running (it may have an empty queue on its last item).
    pub updating: bool,
    /// Runtimes queued by the update button (every outdated feature in turn).
    pub update_queue: std::collections::VecDeque<crate::java::Runtime>,
    /// Successfully updated by the current update run.
    pub update_done: usize,
    /// Failures from the current update run, one line each.
    pub update_failures: Vec<String>,
    /// A runtime-list request is in flight. `stage` alone cannot say this: never
    /// opened also reads as `Loading`.
    fetching: bool,
}

impl Default for JavaUi {
    fn default() -> Self {
        JavaUi {
            stage: JavaStage::Loading,
            runtimes: Vec::new(),
            selected: 0,
            progress: (0, 0, 0.0),
            installed: Vec::new(),
            current: None,
            message: None,
            updating: false,
            update_queue: std::collections::VecDeque::new(),
            update_done: 0,
            update_failures: Vec::new(),
            fetching: false,
        }
    }
}

impl JavaUi {
    /// The runtime under the cursor.
    pub fn selected_runtime(&self) -> Option<&crate::java::Runtime> {
        self.runtimes.get(self.selected)
    }

    /// Whether `major` is already installed.
    pub fn is_installed(&self, major: u32) -> bool {
        self.installed
            .iter()
            .any(|installed| installed.major == major)
    }

    /// The installed build when the API has a newer one for this feature.
    ///
    /// A JRE left over from an older launcher has the same directory name and
    /// the same version, so a missing `javac` counts as something to replace:
    /// the diagnostic tools and the AOT replay both need the JDK.
    ///
    /// Only launcher-managed directory names are compared: a hand-made
    /// `dependencies/java/28` is the user's copy, not something an update should replace.
    pub fn update_for(&self, runtime: &crate::java::Runtime) -> Option<&crate::java::Installed> {
        let installed = self
            .installed
            .iter()
            .find(|installed| installed.major == runtime.major && installed.managed)?;
        (!installed.jdk || crate::java::is_newer(&runtime.version(), &installed.version))
            .then_some(installed)
    }

    /// How many offered features have something to replace on disk: an older
    /// build, or a leftover JRE where the JDK belongs.
    pub fn update_count(&self) -> usize {
        self.runtimes
            .iter()
            .filter(|runtime| self.update_for(runtime).is_some())
            .count()
    }

    /// `12.3 / 49.6 MiB，3.1 MiB/s`, or nothing before anything arrives.
    pub fn progress_text(&self) -> String {
        progress_text(self.progress)
    }
}

impl App {
    // ---- java runtimes ----

    /// Open the Java picker and ask the loop for Adoptium's list.
    /// Show the runtime page, keeping what it already holds.
    ///
    /// The list, the selection and a download in flight all survive a trip to
    /// another page. Only a page with no list yet asks Adoptium.
    pub fn open_java(&mut self) {
        // A download owns this screen's worker slot. Reopening must not replace
        // `JavaUi` (and its Downloading stage) while it runs.
        if self.pages.java.stage == JavaStage::Downloading {
            self.nav.screen = Screen::Java;
            self.feed.status = t!("core_app_java_001").to_string();
            return;
        }
        self.nav.screen = Screen::Java;
        // Cheap (one directory listing), and it is what tells the page which
        // runtimes are already on disk after a download elsewhere.
        self.pages.java.installed = crate::java::installed_runtimes(&self.env.runtimes);
        // One `--version` run; the card has to show what is actually on disk.
        self.refresh_aria2();
        #[cfg(target_os = "linux")]
        self.refresh_gamescope();
        self.refresh_arthas();
        // The Arthas card has its own small manifest, so every visit checks it
        // again: a release published while the launcher stays open must still
        // become an update. A check already in flight, or a download, is left
        // alone.
        if !self.pages.arthas.fetching && !self.pages.arthas.dep.downloading {
            self.start_arthas_check();
        }
        // Empty list and not already loading: first visit, or the last fetch
        // failed. A request still in flight is left alone.
        if self.pages.java.runtimes.is_empty() && !self.pages.java.fetching {
            self.pages.java.stage = JavaStage::Loading;
            self.pages.java.fetching = true;
            self.request(Effect::FetchJavaList);
            self.feed.status = t!("core_app_java_002").to_string();
            self.log(t!("core_app_java_003").to_string());
        } else {
            // A page that already has its list restates what it is showing
            // instead of leaving the previous screen's status line behind.
            self.refresh_java_status();
        }
    }

    /// Restate the page's status line from its current state.
    ///
    /// One runtime means there is nothing to pick: it is either here and
    /// current, here and behind, or not here at all.
    fn refresh_java_status(&mut self) {
        let updates = self.pages.java.update_count();
        self.feed.status = if updates > 0 {
            t!("core_app_java_004", updates = updates).to_string()
        } else if self.pages.java.is_installed(crate::java::FEATURE) {
            t!("core_app_java_005").to_string()
        } else {
            t!("core_app_java_006").to_string()
        };
    }

    /// Ask the loop to download the runtime under the cursor.
    pub fn start_java_download(&mut self) {
        if self.pages.java.stage == JavaStage::Downloading {
            return;
        }
        let Some(runtime) = self.pages.java.selected_runtime().cloned() else {
            return;
        };
        self.start_java_install(runtime);
    }

    /// Update every feature whose installed build is older than the API's.
    pub fn start_java_updates(&mut self) {
        if self.pages.java.stage == JavaStage::Downloading {
            return;
        }
        let outdated: Vec<crate::java::Runtime> = self
            .pages
            .java
            .runtimes
            .iter()
            .filter(|runtime| self.pages.java.update_for(runtime).is_some())
            .cloned()
            .collect();
        if outdated.is_empty() {
            self.feed.status = t!("core_app_java_007").to_string();
            return;
        }
        self.log(t!("core_app_java_008", arg1 = outdated.len()).to_string());
        self.pages.java.updating = true;
        self.pages.java.update_queue = outdated.into();
        self.pages.java.update_done = 0;
        self.pages.java.update_failures.clear();
        self.start_next_update();
    }

    /// Start the next queued update, or report the end of the batch.
    fn start_next_update(&mut self) {
        let Some(runtime) = self.pages.java.update_queue.pop_front() else {
            let failures = self.pages.java.update_failures.len();
            let done = self.pages.java.update_done;
            self.pages.java.updating = false;
            self.pages.java.stage = if failures == 0 {
                JavaStage::Done
            } else {
                JavaStage::Failed
            };
            self.pages.java.current = None;
            self.pages.java.progress = (0, 0, 0.0);
            self.pages.java.message = Some(if failures == 0 {
                t!("core_app_java_009", done = done).to_string()
            } else {
                t!(
                    "core_app_java_024",
                    done = done,
                    failures = failures,
                    arg1 = self
                        .pages
                        .java
                        .update_failures
                        .join(t!("core_app_java_010").as_ref())
                )
                .to_string()
            });
            self.feed.status = self.pages.java.message.clone().unwrap_or_default();
            if let Some(message) = self.pages.java.message.clone() {
                self.log(message);
            }
            return;
        };
        self.pages.java.selected = self
            .pages
            .java
            .runtimes
            .iter()
            .position(|candidate| candidate.major == runtime.major)
            .unwrap_or(self.pages.java.selected);
        self.start_java_install(runtime);
    }

    /// Download one specific runtime.
    fn start_java_install(&mut self, runtime: crate::java::Runtime) {
        let proxy = self.config.settings.github_proxy.clone();
        let urls = crate::java::candidates(&runtime, &proxy);
        self.pages.java.stage = JavaStage::Downloading;
        self.pages.java.current = Some(runtime.major);
        self.pages.java.progress = (0, 0, 0.0);
        self.pages.java.message = None;
        self.feed.status = t!("core_app_java_011", arg1 = runtime.major).to_string();
        self.log(match crate::java::normalize_proxy(&proxy) {
            Some(proxy) => t!(
                "core_app_java_012",
                arg1 = runtime.major,
                arg2 = runtime.version(),
                proxy = proxy
            )
            .to_string(),
            None => t!(
                "core_app_java_013",
                arg1 = runtime.major,
                arg2 = runtime.version()
            )
            .to_string(),
        });
        self.request(Effect::InstallJava { runtime, urls });
    }

    /// Apply an event from the Java worker.
    pub fn handle_java_event(&mut self, event: crate::java::Event) {
        use crate::java::Event;
        match event {
            Event::Listed(runtimes) => {
                self.pages.java.fetching = false;
                self.log(t!("core_app_java_014", arg1 = runtimes.len()).to_string());
                self.pages.java.runtimes = runtimes;
                self.pages.java.selected = self
                    .pages
                    .java
                    .selected
                    .min(self.pages.java.runtimes.len().saturating_sub(1));
                // A list requested before a download started must not replace the
                // Downloading stage or its progress.
                if self.pages.java.stage == JavaStage::Downloading {
                    return;
                }
                self.pages.java.stage = JavaStage::Picking;
                let updates = self.pages.java.update_count();
                if updates > 0 {
                    self.log(t!("core_app_java_015", updates = updates).to_string());
                }
                self.refresh_java_status();
            }
            Event::Log(line) => self.log(line),
            Event::Progress { done, total, speed } => {
                self.pages.java.progress = (done, total, speed);
                self.feed.status = t!(
                    "core_app_java_016",
                    arg1 = self.pages.java.current.unwrap_or_default(),
                    arg2 = self.pages.java.progress_text()
                )
                .to_string();
            }
            Event::Installed {
                major,
                version,
                java,
            } => {
                self.pages.java.progress = (0, 0, 0.0);
                self.pages.java.installed = crate::java::installed_runtimes(&self.env.runtimes);
                // One `--version` run; the card has to show what is actually on disk.
                self.refresh_aria2();
                self.log(
                    t!(
                        "core_app_java_025",
                        major = major,
                        version = version,
                        arg1 = java.display()
                    )
                    .to_string(),
                );
                if self.pages.java.updating {
                    self.pages.java.update_done += 1;
                    self.log(t!("core_app_java_017", major = major, version = version).to_string());
                    self.start_next_update();
                } else {
                    self.pages.java.stage = JavaStage::Done;
                    self.pages.java.current = None;
                    self.pages.java.message =
                        Some(t!("core_app_java_018", major = major, version = version).to_string());
                    self.feed.status =
                        t!("core_app_java_019", major = major, arg1 = java.display()).to_string();
                }
            }
            Event::Failed(message) => {
                self.pages.java.progress = (0, 0, 0.0);
                if self.pages.java.updating {
                    let major = self.pages.java.current.unwrap_or_default();
                    self.pages.java.update_failures.push(
                        t!("core_app_java_020", major = major, message = message).to_string(),
                    );
                    self.log(t!("core_app_java_021", major = major, message = message).to_string());
                    self.start_next_update();
                } else {
                    self.pages.java.fetching = false;
                    self.pages.java.stage = JavaStage::Failed;
                    self.pages.java.message = Some(message.clone());
                    self.feed.status = t!("core_app_java_022").to_string();
                    self.log(t!("core_app_java_023", message = message).to_string());
                }
            }
        }
    }
}
