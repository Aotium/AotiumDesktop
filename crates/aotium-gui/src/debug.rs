//! Debug menu: attach Arthas to the selected instance while it runs.
//!
//! The launcher only knows the processes it spawned. An instance started by
//! another launcher, or before this window opened, has no pid here; the menu
//! says so instead of guessing with a process scan, and never substitutes a
//! different running instance for the one that is selected.
//!
//! Everything slow lives in `aotium_core::arthas`: picking a free loopback port,
//! running the agent through `arthas-core.jar`, and waiting for the WebUI to answer.
//! This module looks up the installed Arthas, keeps the running games, and turns
//! a report into the log line and the browser request.

use super::*;

/// The game process the debug menu can attach to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GameRun {
    pub(crate) dir: String,
    pub(crate) pid: u32,
}

pub(crate) fn deliver_arthas(launcher: &mut Launcher, event: aotium_core::arthas::Event) {
    use aotium_core::arthas::Event;
    match event {
        Event::Log(line) => launcher.state.log(line),
        Event::Ready { port: _, url } => {
            launcher.state.feed.status = t!("gui_debug_001", url = url).to_string();
            launcher
                .state
                .log(t!("gui_debug_002", url = url).to_string());
            launcher.state.request_ui(UiRequest::OpenBrowser(url));
        }
        Event::Failed { reason } => {
            launcher.state.feed.status = t!("gui_debug_003").to_string();
            launcher
                .state
                .log(t!("gui_debug_004", reason = reason).to_string());
        }
    }
}

pub(crate) fn arthas_done(event: &aotium_core::arthas::Event) -> bool {
    use aotium_core::arthas::Event;
    matches!(event, Event::Ready { .. } | Event::Failed { .. })
}

/// One launcher-owned X11 filter, running for a debug launch.
///
/// The filter outlives the launch request: it has to be listening before the
/// game starts, and it writes a log whose name carries the Java pid, which only
/// exists afterwards.
#[cfg(target_os = "linux")]
pub(crate) struct DebugSession {
    pub(crate) session: aotium_core::xfilter_debug::Session,
    /// This filter still belongs to the *next* launch. Cleared when that launch
    /// takes the options, so a later normal launch is never sent through it.
    pub(crate) armed: bool,
    /// When the filter was armed; a launch that never comes disarmes it, so a
    /// refused launch cannot leave the next ordinary one behind the proxy.
    pub(crate) armed_at: std::time::Instant,
    /// The Java pid the proxy is filtering, once the game reported it.
    pub(crate) game_pid: Option<u32>,
}

/// Apply one report from the running debug proxy.
#[cfg(target_os = "linux")]
pub(crate) fn deliver_xfilter_debug(
    launcher: &mut Launcher,
    event: aotium_core::xfilter_debug::Event,
) {
    use aotium_core::xfilter_debug::Event;
    match event {
        Event::Line(line) => launcher
            .state
            .log(t!("gui_debug_019", line = line).to_string()),
        Event::LogFile(path) => {
            let line = t!("gui_debug_018", path = path.display()).to_string();
            launcher.state.feed.status = line.clone();
            launcher.state.log(line);
        }
        Event::Closed => {
            launcher.state.log(t!("gui_debug_020").to_string());
        }
    }
}

/// Whether a report ends the proxy's worker bridge.
#[cfg(target_os = "linux")]
pub(crate) fn xfilter_debug_done(event: &aotium_core::xfilter_debug::Event) -> bool {
    matches!(event, aotium_core::xfilter_debug::Event::Closed)
}

impl Launcher {
    /// Attach Arthas to the selected instance, and only that instance.
    ///
    /// A version started outside this window has no pid to attach to, so the
    /// attempt fails here instead of falling back to whichever other instance
    /// happens to be running.
    pub(crate) fn attach_arthas(&mut self, cx: &mut Context<Self>) {
        self.chrome.titlebar_menu = None;
        if self.shell.blocked {
            return;
        }
        let Some(dir) = self
            .state
            .selected_version()
            .map(|version| version.dir.clone())
        else {
            self.state.feed.status = t!("gui_debug_005").to_string();
            self.state.log(self.state.feed.status.clone());
            self.refresh(cx);
            return;
        };
        let Some(game) = self
            .chrome
            .running_games
            .iter()
            .find(|game| game.dir == dir)
            .cloned()
        else {
            self.state.feed.status = t!("gui_debug_006", dir = dir).to_string();
            self.state.log(t!("gui_debug_007", dir = dir).to_string());
            self.refresh(cx);
            return;
        };
        if self.shell.tasks.running(TaskKind::Arthas) {
            self.state.log(t!("gui_debug_008").to_string());
            self.refresh(cx);
            return;
        }
        let Some(home) = arthas::installed(&self.paths.dependencies) else {
            self.state.log(t!("gui_debug_009").to_string());
            self.state.feed.status = t!("gui_debug_010").to_string();
            self.refresh(cx);
            return;
        };
        self.state.feed.status = t!("gui_debug_011", arg1 = game.dir).to_string();
        self.state
            .log(t!("gui_debug_012", arg1 = game.dir, arg2 = game.pid).to_string());
        let rx = aotium_core::arthas::spawn(game.pid, self.paths.runtimes.clone(), home);
        self.shell
            .tasks
            .watch(TaskKind::Arthas, rx, deliver_arthas, arthas_done);
        self.refresh(cx);
    }
}

#[cfg(target_os = "linux")]
impl Launcher {
    /// Whether 调试 → 启动并调试 X11 过滤器 is usable.
    ///
    /// Two states make it unusable, and they are the same two that grey out the
    /// filter switch in 设置 → 沙盒: the filter itself is switched off, or the
    /// sandbox is off, which greys the switch as well (the filter only exists on
    /// the sandbox launch path). Anything else may start the proxy.
    pub(crate) fn xfilter_debug_available(&self) -> bool {
        !self.state.config.settings.disable_xfilter && !self.state.config.settings.disable_sandbox
    }

    /// 调试 → 启动并调试 X11 过滤器(L)…
    ///
    /// Starts the launcher's own filter proxy first (a re-exec of this binary
    /// in its `--aotium-xfilter` mode), then the selected instance behind it.
    /// The proxy's operation log lands in `data/logs`, named after the instance
    /// and the Java pid the proxy is filtering.
    ///
    /// The proxy is armed here and consumed by the next launch: the game needs
    /// the proxy's `DISPLAY` before it starts, and the launch goes through the
    /// ordinary token refresh, so the two cannot be started in one call.
    pub(crate) fn launch_and_debug_xfilter(&mut self, cx: &mut Context<Self>) {
        self.chrome.titlebar_menu = None;
        if self.shell.blocked {
            return;
        }
        if !self.xfilter_debug_available() {
            self.state.feed.status = t!("gui_debug_013").to_string();
            self.state.log(self.state.feed.status.clone());
            self.refresh(cx);
            return;
        }
        if self.chrome.xfilter_debug.is_some() {
            self.state.log(t!("gui_debug_021").to_string());
            self.refresh(cx);
            return;
        }
        let Some(dir) = self
            .state
            .selected_version()
            .map(|version| version.dir.clone())
        else {
            self.state.feed.status = t!("gui_debug_014").to_string();
            self.state.log(self.state.feed.status.clone());
            self.refresh(cx);
            return;
        };
        // The filter forwards to the host display, so there has to be one. A
        // pure-Wayland session has no X11 surface to filter, which is also why
        // the sandbox skips the filter there.
        let Some(host_display) = std::env::var_os("DISPLAY").filter(|value| !value.is_empty())
        else {
            self.state.feed.status = t!("gui_debug_015").to_string();
            self.state.log(self.state.feed.status.clone());
            self.refresh(cx);
            return;
        };
        let host_display = host_display.to_string_lossy().into_owned();
        let host_auth = std::env::var_os("XAUTHORITY")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| std::path::PathBuf::from(home).join(".Xauthority"))
            })
            .filter(|path| path.is_file());
        let logs = self.paths.root.join(aotium_core::paths::LOGS);
        match aotium_core::xfilter_debug::start(&dir, &logs, &host_display, host_auth) {
            Ok((session, rx)) => {
                let proxy_pid = session.proxy_pid;
                let line = t!("gui_debug_016", dir = dir, pid = proxy_pid).to_string();
                self.state.feed.status = line.clone();
                self.state.log(line);
                self.chrome.xfilter_debug = Some(DebugSession {
                    session,
                    armed: true,
                    armed_at: std::time::Instant::now(),
                    game_pid: None,
                });
                self.shell.tasks.watch(
                    TaskKind::XfilterDebug,
                    rx,
                    deliver_xfilter_debug,
                    xfilter_debug_done,
                );
                // The proxy is listening; the launch that follows picks it up.
                self.state.request_launch();
            }
            Err(error) => {
                self.state.feed.status = t!("gui_debug_017", reason = error).to_string();
                self.state.log(self.state.feed.status.clone());
            }
        }
        self.refresh(cx);
    }

    /// Hand the armed proxy to the next launch: the sandbox mounts that proxy's
    /// socket and cookie, so the launch stays confined and simply talks to the
    /// filter instead of the host display.
    ///
    /// Returns the override for that one launch, if this session is armed.
    pub(crate) fn take_xfilter_debug_launch(
        &mut self,
    ) -> Option<aotium_core::launch::XfilterDebug> {
        let debug = self.chrome.xfilter_debug.as_mut()?;
        if !debug.armed {
            return None;
        }
        debug.armed = false;
        let plan = debug.session.plan.clone();
        Some(aotium_core::launch::XfilterDebug {
            display: plan.display,
            auth: plan.auth,
        })
    }

    /// Drop a filter that was armed for a launch which never took it.
    ///
    /// Called from the event loop: a refused launch (a missing dependency, a
    /// training run in progress) leaves the filter unused, and leaving it armed
    /// would send some later ordinary launch through it, unsandboxed.
    pub(crate) fn expire_xfilter_debug(&mut self) {
        const ARM_TTL: std::time::Duration = std::time::Duration::from_secs(90);
        let stale = self
            .chrome
            .xfilter_debug
            .as_ref()
            .is_some_and(|debug| debug.armed && debug.armed_at.elapsed() > ARM_TTL);
        if stale {
            self.chrome.xfilter_debug = None;
        }
    }

    /// The game exists now: the proxy learns which pid it filters, which is what
    /// the log file is named after.
    pub(crate) fn xfilter_debug_game_started(&mut self, pid: u32) {
        let Some(debug) = self.chrome.xfilter_debug.as_mut() else {
            return;
        };
        debug.armed = false;
        debug.game_pid = Some(pid);
        debug.session.set_game_pid(pid);
    }

    /// Drop the filter when the run it belonged to is over.
    ///
    /// `pid` is the process that ended; an unrelated game exiting must not take
    /// the filter down, and a filter still waiting for its launch is kept (it
    /// expires on its own if that launch never comes).
    pub(crate) fn finish_xfilter_debug(&mut self, pid: u32) {
        let belongs = self
            .chrome
            .xfilter_debug
            .as_ref()
            .is_some_and(|debug| debug.game_pid == Some(pid));
        if belongs {
            self.chrome.xfilter_debug = None;
        }
    }
}
