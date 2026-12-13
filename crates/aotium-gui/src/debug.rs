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
            launcher.state.feed.status = format!("Arthas 已附加：{url}");
            launcher
                .state
                .log(format!("Arthas WebUI 已在浏览器打开：{url}"));
            launcher.state.request_ui(UiRequest::OpenBrowser(url));
        }
        Event::Failed { reason } => {
            launcher.state.feed.status = "Arthas 附加失败".to_string();
            launcher.state.log(format!("Arthas 附加失败：{reason}"));
        }
    }
}

pub(crate) fn arthas_done(event: &aotium_core::arthas::Event) -> bool {
    use aotium_core::arthas::Event;
    matches!(event, Event::Ready { .. } | Event::Failed { .. })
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
            self.state.feed.status = "没有选中的实例，无法附加 Arthas".to_string();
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
            self.state.feed.status = format!("{dir} 没有在运行，无法附加 Arthas");
            self.state.log(format!(
                "{dir} 没有在运行（只识别本启动器启动的实例），无法附加 Arthas"
            ));
            self.refresh(cx);
            return;
        };
        if self.shell.tasks.running(TaskKind::Arthas) {
            self.state.log("Arthas 附加已在进行中");
            self.refresh(cx);
            return;
        }
        let Some(home) = arthas::installed(&self.paths.dependencies) else {
            self.state
                .log("Arthas 尚未安装：到 依赖 → 可选的 → Arthas 点安装后再试");
            self.state.feed.status = "Arthas 尚未安装".to_string();
            self.refresh(cx);
            return;
        };
        self.state.feed.status = format!("正在把 Arthas 附加到 {}…", game.dir);
        self.state.log(format!(
            "正在把 Arthas 附加到 {}（pid {}）…",
            game.dir, game.pid
        ));
        let rx = aotium_core::arthas::spawn(game.pid, self.paths.runtimes.clone(), home);
        self.shell
            .tasks
            .watch(TaskKind::Arthas, rx, deliver_arthas, arthas_done);
        self.refresh(cx);
    }
}
