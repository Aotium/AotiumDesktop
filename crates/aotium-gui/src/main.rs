//! Aotium's desktop front-end.
//!
//! All screen state and every action live in `aotium_core::app`; this crate
//! draws that state and runs the effects it queues. Workers (token refresh,
//! login, downloads, the game process) report through channels, and the state
//! machine turns those reports into the next status line.

// Explorer launches the executable directly instead of through a terminal.
// Without this, Windows gives the console subsystem's window its own cmd box
// next to the launcher.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::StyledExt;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState, SliderValue};
use gpui_kit::component::{TitleBar, TITLE_BAR_HEIGHT};
use gpui_kit::*;

use crate::platform::{copy_to_clipboard, open_browser, open_folder};
use crate::widgets::{button, LogView};
use aotium_core::app::{
    App as State, BlockedOn, DownloadStage, Effect, JavaStage, LoginStep, ModrinthTab, MusicFocus,
    MusicKind, Screen, TaskKind, UiRequest, VersionFilter,
};
use aotium_core::install::{self, InstallEvent};
use aotium_core::launch;
use aotium_core::login::{self, LoginEvent};
use aotium_core::version::VersionKind;
use aotium_core::{
    accounts, aot, aria2, arthas, audio, cleanup, discover, instance, java, logfile, modrinth,
    music, paths::Paths, repair, session, tinyremapper, version_tree::RowKind,
};

use crate::design_tokens::{color, font, layout, radius, space, stroke, weight};

#[rustfmt::skip]
mod design_tokens;
mod debug;
mod focus;
mod fonts;
mod icons;
mod theme;

mod loading;
mod menu;
mod platform;
mod render;
mod runtime;
use render::about_link;
mod screens;
mod sidebar;
mod skin;
mod tasks;
mod titlebar;
mod widgets;

pub(crate) use gpui_kit::prelude::StatefulInteractiveElement;
use titlebar::*;

pub(crate) use loading::LoadingKey;

/// The commit this binary was built from, stamped by `build.rs`: seven hex
/// digits, suffixed `-dirty` when the checkout had uncommitted changes, or
/// `unknown` when the build found neither a named commit nor a `git` checkout.
const COMMIT: &str = env!("AOTIUM_BUILD_COMMIT");

struct Launcher {
    state: State,
    client: reqwest::Client,
    /// Held for the life of the window: two instances sharing `data/` would race
    /// on the log, the cache and the version tree. Never read — the lock lives on
    /// the open handle, and dropping the field would release it.
    _instance: Option<instance::InstanceLock>,
    /// True when another launcher owns the data directory: nothing here may
    /// write to it, so only quitting works.
    blocked: bool,
    /// Every background worker's channel, drained in one place.
    tasks: tasks::Tasks,
    /// Delayed-show / minimum-visible state for network-backed lists.
    loading: loading::LoadingGates,
    /// One pending presentation wakeup, so timers do not pile up.
    loading_wake: Option<Instant>,
    /// The home screen's log pane (scroll handle, follow state).
    log: LogView,
    /// The home and account lists' scroll handles, owned here so keyboard focus
    /// can scroll the highlighted row into view.
    home_scroll: ScrollHandle,
    accounts_scroll: ScrollHandle,
    music_versions_scroll: ScrollHandle,
    music_tracks_scroll: ScrollHandle,
    /// The download screen's scrollbar.
    download_scroll: ScrollHandle,
    /// Modrinth's results, detail and installed lists.
    mods_scroll: ScrollHandle,
    mods_detail_scroll: ScrollHandle,
    mods_installed_scroll: ScrollHandle,
    mods_log: LogView,
    /// Modrinth modpacks: search results and version picker.
    modpacks_scroll: ScrollHandle,
    modpacks_detail_scroll: ScrollHandle,
    /// Whether the mod page's install-destination dropdown is open.
    mods_instance_menu: bool,
    /// Decoded Modrinth icons, keyed by CDN URL. `None` means the fetch failed;
    /// the row then keeps its letter tile instead of retrying every frame.
    mod_icons: HashMap<String, Option<Arc<Image>>>,
    /// URLs whose icon is currently being fetched.
    mod_icons_loading: std::collections::HashSet<String>,
    /// Blocking client for icon fetches: GPUI's executor is not a Tokio
    /// runtime, so reqwest's async client cannot be awaited there.
    icon_client: reqwest::blocking::Client,
    /// The install screen's activity pane.
    install_log: LogView,
    /// The player's skin in the sidebar; empty for an offline account.
    skin_preview: skin::SkinPreview,
    /// Whether the pointer is over the sidebar, for the hover-expanded mode.
    sidebar_hovered: bool,
    /// Last frame's [`Launcher::modal_open`], so the hover state can be reset
    /// once a dialog closes.
    modal_was_open: bool,
    /// The download cursor last seen, so keyboard movement can scroll it into
    /// view without fighting the user's own wheel/drag scrolling.
    download_cursor_seen: usize,
    /// `data/日志/aotium.log`; `None` once a write failed, so a full disk does
    /// not fail again on every frame.
    log_file: Option<logfile::LogFile>,
    /// Who receives navigation keys. Tab returns focus here so text fields
    /// cannot swallow the next key; typing still goes to a clicked field.
    focus_handle: FocusHandle,
    /// Focusing in `open_window`'s callback is too early: the div does not exist
    /// yet and the first draw drops the focus again, so it is retried once the
    /// view has rendered.
    focus_scheduled: bool,
    /// Text fields, created on first use because `InputState::new` needs a window.
    search: Option<Entity<InputState>>,
    search_sub: Option<Subscription>,
    /// The Modrinth search box, created on first use like the download one.
    mods_search: Option<Entity<InputState>>,
    mods_search_sub: Option<Subscription>,
    /// The modpack search box.
    modpacks_search: Option<Entity<InputState>>,
    modpacks_search_sub: Option<Subscription>,
    app_id_input: Option<Entity<InputState>>,
    app_id_sub: Option<Subscription>,
    offline_input: Option<Entity<InputState>>,
    offline_sub: Option<Subscription>,
    /// The inline instance-name editor. Created on first rename, like the other
    /// fields, and reused for every row; `rename_dir` says which row owns it.
    rename_input: Option<Entity<InputState>>,
    rename_sub: Option<Subscription>,
    /// The version directory being renamed in place, if any.
    rename_dir: Option<String>,
    /// Focus requests for the rename editor: while it opens, the field takes
    /// the keyboard; after it closes, the window root gets it back so Tab and
    /// Enter navigation keep working.
    rename_focus_input: bool,
    rename_focus_back: bool,
    /// The GitHub proxy field on the settings page. Kept separate from
    /// `state.settings` so typing only reaches 配置.toml after "保存".
    github_proxy_input: Option<Entity<InputState>>,
    /// The accent hex field on the settings page; presets and Apply write the
    /// canonical value back into it.
    accent_input: Option<Entity<InputState>>,
    /// A rejected accent input, shown under the swatches until the next apply.
    accent_note: Option<String>,
    /// The audio worker's command side. Its reports live in [`Tasks`], and the
    /// worker is started on the first sound: a launcher that never plays
    /// anything must not open an audio device.
    music_audio: Option<Sender<audio::Command>>,
    /// The music transport's two sliders. Both are created on first use, like the
    /// text fields, because a slider needs a window.
    music_progress: Option<Entity<SliderState>>,
    music_progress_sub: Option<Subscription>,
    music_volume: Option<Entity<SliderState>>,
    music_volume_sub: Option<Subscription>,
    /// The settings page's heap slider, created on first use for the same reason.
    memory_slider: Option<Entity<SliderState>>,
    memory_slider_sub: Option<Subscription>,
    /// True while the pointer drags the progress bar, so the clock does not fight
    /// the drag by writing the position back into the slider.
    music_seeking: bool,
    /// The last value written into the progress slider, to skip redundant writes
    /// (each one asks for another frame).
    music_progress_seen: f32,
    /// `data/配置.toml`; edits to the persisted fields are written back here.
    settings_path: std::path::PathBuf,
    /// `data/缓存`, the directory the settings page's cache button clears.
    cache_dir: std::path::PathBuf,
    /// `data/`, the folder 文件 → 打开数据目录 shows.
    data_root: std::path::PathBuf,
    /// `data/依赖/java`, the managed JDK used to attach Arthas.
    runtimes: std::path::PathBuf,
    /// `data/依赖`, where the Arthas release is installed.
    dependencies: std::path::PathBuf,
    /// Games this window started, in start order; the debug menu attaches
    /// to the newest one that is still running.
    running_games: Vec<debug::GameRun>,
    /// The open title bar menu, if one is down.
    titlebar_menu: Option<TitlebarMenu>,
    /// The Help → About dialog is on screen.
    about_open: bool,
    /// The settings last written to disk, so a repaint that changes nothing does
    /// not rewrite the file.
    settings_saved: aotium_core::settings::Settings,
    /// The screen the keyboard focus queue was last built for. A change clears
    /// the highlighted element instead of carrying an index into a new screen.
    focus_screen: Screen,
}

impl Launcher {
    fn new(cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let data = Paths::discover();
        // A fresh install has no `data/` tree at all. Create it before scanning,
        // and point MDT at its portable cache before any worker starts.
        let mut startup_notes = Vec::new();
        if let Err(error) = data.ensure() {
            startup_notes.push(format!(
                "无法创建数据目录 {}：{error}",
                data.root().display()
            ));
        }
        // Take the lock before anything else touches `data/`.
        let instance = match instance::acquire(data.root()) {
            Ok(lock) => Some(lock),
            Err(error) => {
                startup_notes.push(format!("{error}：只能退出"));
                None
            }
        };
        let blocked = instance.is_none();
        let cache = match data.adopt_vendor_cache() {
            Ok(cache) => Some(cache),
            Err(error) => {
                startup_notes.push(format!(
                    "无法创建缓存目录 {}：{error}",
                    data.cache().display()
                ));
                None
            }
        };
        let root = data.game();
        let mut state = State::new(
            root.clone(),
            data.accounts(),
            discover::scan(&root),
            accounts::list(&data.accounts()),
        );
        state.set_runtimes(data.runtimes());
        state.set_dependencies(data.dependencies());
        state.launch_options.fastmenu_agent =
            Some(data.root().join("缓存").join("fastmenu-agent.jar"));
        let settings_path = aotium_core::settings::Settings::path(data.root());
        let cache_dir = data.cache();
        let (settings, error) = aotium_core::settings::load(&settings_path);
        // The state machine starts from the built-in launch defaults; the file
        // is what the user keeps their heap and window size in, so apply it here.
        state.launch_options.memory_mb = settings.memory_mb;
        state.launch_options.width = settings.window_width;
        state.launch_options.height = settings.window_height;
        let theme = settings.theme;
        let accent = settings.accent.clone();
        // The picker opens on the kind filter last used; the list itself is
        // fetched later, and `apply_filter` honours this value when it arrives.
        state.download.filter = settings.download_filter;
        state.settings = settings;
        // Apply the persisted scheme before the first frame, then bring back the
        // account the user last switched to.
        theme::set(theme, &accent, cx);
        state.restore_account();
        for note in startup_notes {
            state.log(note);
        }
        if let Some(error) = error {
            state.log(format!("配置失败：{error}"));
        }
        if let Some(cache) = cache {
            // Only a cache inside our own tree is ours to prune: an `MDT_HOME`
            // pointing elsewhere may be shared with another launcher.
            if cache.starts_with(data.root()) {
                state.cache = Some(cache);
            }
        }
        let log_file = match logfile::LogFile::open(&data.log_file()) {
            Ok(file) => Some(file),
            Err(error) => {
                state.log(format!("日志打不开：{error}"));
                None
            }
        };
        // One policy for every request the front-end makes; see `core::http`.
        let client = match aotium_core::http::async_client() {
            Ok(client) => client,
            Err(error) => {
                state.log(format!("{error}，用默认 HTTP"));
                reqwest::Client::new()
            }
        };
        let icon_client = match aotium_core::http::blocking_client(Duration::from_secs(20)) {
            Ok(client) => client,
            Err(error) => {
                state.log(format!("{error}，图标注走默认"));
                reqwest::blocking::Client::new()
            }
        };
        if blocked {
            state.status = "这个数据目录已被占用".to_string();
        }
        let settings_saved = state.settings.clone();
        let focus_screen = state.screen;
        let data_root = data.root().to_path_buf();
        let runtimes = data.runtimes();
        let dependencies = data.dependencies();
        Self {
            state,
            client,
            _instance: instance,
            blocked,
            tasks: tasks::Tasks::new(),
            loading: loading::LoadingGates::new(),
            loading_wake: None,
            log: LogView::default(),
            home_scroll: ScrollHandle::default(),
            accounts_scroll: ScrollHandle::default(),
            music_versions_scroll: ScrollHandle::default(),
            music_tracks_scroll: ScrollHandle::default(),
            download_scroll: ScrollHandle::default(),
            mods_scroll: ScrollHandle::default(),
            mods_detail_scroll: ScrollHandle::default(),
            mods_installed_scroll: ScrollHandle::default(),
            mods_log: LogView::default(),
            modpacks_scroll: ScrollHandle::default(),
            modpacks_detail_scroll: ScrollHandle::default(),
            mods_instance_menu: false,
            mod_icons: HashMap::new(),
            mod_icons_loading: std::collections::HashSet::new(),
            icon_client,
            install_log: LogView::default(),
            skin_preview: skin::SkinPreview::default(),
            sidebar_hovered: false,
            modal_was_open: false,
            download_cursor_seen: 0,
            log_file,
            focus_handle,
            focus_scheduled: false,
            search: None,
            search_sub: None,
            mods_search: None,
            mods_search_sub: None,
            modpacks_search: None,
            modpacks_search_sub: None,
            app_id_input: None,
            app_id_sub: None,
            offline_input: None,
            offline_sub: None,
            rename_input: None,
            rename_sub: None,
            rename_dir: None,
            rename_focus_input: false,
            rename_focus_back: false,
            github_proxy_input: None,
            accent_input: None,
            accent_note: None,
            music_audio: None,
            music_progress: None,
            music_progress_sub: None,
            music_volume: None,
            music_volume_sub: None,
            music_seeking: false,
            music_progress_seen: 0.0,
            memory_slider: None,
            memory_slider_sub: None,
            settings_path,
            cache_dir,
            data_root,
            runtimes,
            dependencies,
            running_games: Vec::new(),
            titlebar_menu: None,
            about_open: false,
            settings_saved,
            focus_screen,
        }
    }
}

impl Launcher {
    /// One menu bar entry with its dropdown when it is the open one.
    fn titlebar_menu_entry(
        &self,
        id: &'static str,
        label: &'static str,
        menu: TitlebarMenu,
        colors: &'static color::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.titlebar_menu == Some(menu);
        let mut entry = div().relative().h_full().child(
            titlebar_menu(id, label, colors, open, cx, move |this, cx| {
                this.toggle_titlebar_menu(menu, cx)
            })
            // Windows-style menu tracking: once one menu is open, entering a
            // neighbouring menu button switches to that menu without a click.
            .on_mouse_move(cx.listener(
                move |this: &mut Launcher, _event, _window, cx| {
                    if this.titlebar_menu.is_some() && this.titlebar_menu != Some(menu) {
                        this.titlebar_menu = Some(menu);
                        cx.notify();
                    }
                },
            )),
        );
        if open {
            // Deferred: the menu hangs over the page below, not under it in
            // paint order.
            entry = entry.child(deferred(titlebar_menu_popup(menu, colors, cx)));
        }
        entry
    }

    /// Toggle a title bar menu.
    fn toggle_titlebar_menu(&mut self, menu: TitlebarMenu, cx: &mut Context<Self>) {
        self.titlebar_menu = (self.titlebar_menu != Some(menu)).then_some(menu);
        cx.notify();
    }

    /// Alt+letter, as printed in the menu labels.
    ///
    /// Returns whether the key belonged to the menu bar, so the focus walk never
    /// sees a mnemonic it would otherwise ignore.
    fn on_mnemonic(&mut self, letter: char, cx: &mut Context<Self>) -> bool {
        // An open menu picks its own letters first: 文件 → 打开数据目录(O)…
        match (self.titlebar_menu, letter) {
            (Some(TitlebarMenu::File), 'I') => {
                self.import_modpack(cx);
                return true;
            }
            (Some(TitlebarMenu::File), 'E') => {
                self.export_modpack(cx);
                return true;
            }
            (Some(TitlebarMenu::File), 'O') => {
                self.open_data_folder(cx);
                return true;
            }
            (Some(TitlebarMenu::Run), 'C') => {
                self.titlebar_menu = None;
                self.state.request_copy_launch_command();
                self.refresh(cx);
                return true;
            }
            (Some(TitlebarMenu::Run), 'E') => {
                self.titlebar_menu = None;
                self.export_script(cx);
                return true;
            }
            (Some(TitlebarMenu::Help), 'A') => {
                self.open_about(cx);
                return true;
            }
            (Some(TitlebarMenu::Debug), 'A') => {
                self.attach_arthas(cx);
                return true;
            }
            _ => {}
        }
        let menu = match letter {
            'F' => TitlebarMenu::File,
            'R' => TitlebarMenu::Run,
            'D' => TitlebarMenu::Debug,
            'H' => TitlebarMenu::Help,
            _ => return false,
        };
        self.toggle_titlebar_menu(menu, cx);
        true
    }

    /// Help → About, also reachable with F1.
    fn open_about(&mut self, cx: &mut Context<Self>) {
        self.titlebar_menu = None;
        self.about_open = true;
        // The dialog owns the keyboard while it is open.
        focus::reset(cx);
        self.refresh(cx);
    }

    /// Whether a modal owns the window right now.
    ///
    /// The sidebar stays out of the way while one is open: it stops expanding on
    /// hover and stops taking clicks, and its floating layer is drawn under the
    /// scrim.
    fn modal_open(&self) -> bool {
        self.about_open || self.state.uninstall_pending()
    }

    fn close_about(&mut self, cx: &mut Context<Self>) {
        self.about_open = false;
        self.refresh(cx);
    }

    /// 运行 → 导出启动脚本(E)…
    ///
    /// Asks the desktop for a place to put it: the file is the player's, and
    /// only they know whether it belongs next to the instance, on the desktop,
    /// or beside the crash report they are about to write.
    fn export_script(&mut self, cx: &mut Context<Self>) {
        let Some(version) = self.state.selected_version() else {
            self.state.log("没有选中的版本");
            cx.notify();
            return;
        };
        let directory = self.state.root.join("versions").join(&version.dir);
        let prompt = cx.prompt_for_new_path(&directory, Some(launch::SCRIPT_NAME));
        cx.spawn(async move |this, cx| {
            let answer = match prompt.await {
                Ok(answer) => answer,
                Err(_) => return,
            };
            match answer {
                Ok(Some(path)) => {
                    let _ = this.update(cx, |this, cx| this.export_script_to(path, cx));
                }
                // Cancelled: nothing to say, the dialog already said it.
                Ok(None) => {}
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.state.log(format!("无法打开保存对话框：{error}"));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// The save dialog picked `path`; the worker writes as soon as it has the
    /// command.
    fn export_script_to(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.state.request_export_launch_script(path);
        self.refresh(cx);
    }

    /// 文件 → 导入整合包文件(I)…
    ///
    /// Local `.mrpack` import works without the Modrinth page: the player may
    /// have downloaded the pack in a browser, and the file already contains
    /// everything the installer needs.
    fn import_modpack(&mut self, cx: &mut Context<Self>) {
        self.titlebar_menu = None;
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 .mrpack 文件".into()),
        });
        cx.spawn(async move |this, cx| {
            let answer = match prompt.await {
                Ok(answer) => answer,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.state.log(format!("无法打开文件对话框：{error}"));
                        cx.notify();
                    });
                    return;
                }
            };
            match answer {
                Ok(Some(paths)) => {
                    if let Some(path) = paths.into_iter().next() {
                        let _ = this.update(cx, |this, cx| {
                            this.state.import_modpack(path);
                            this.refresh(cx);
                        });
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.state.log(format!("无法打开文件对话框：{error}"));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// 文件 → 导出为整合包(E)…
    ///
    /// The selected instance becomes a self-contained `.mrpack`: its mods,
    /// configs and resource packs go into `overrides/`.
    fn export_modpack(&mut self, cx: &mut Context<Self>) {
        self.titlebar_menu = None;
        let Some(version) = self.state.selected_version() else {
            self.state.log("没有选中的版本");
            cx.notify();
            return;
        };
        let directory = self.state.root.join("versions").join(&version.dir);
        let suggested = format!("{}.mrpack", version.dir);
        let prompt = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let answer = match prompt.await {
                Ok(answer) => answer,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.state.log(format!("无法打开保存对话框：{error}"));
                        cx.notify();
                    });
                    return;
                }
            };
            match answer {
                Ok(Some(path)) => {
                    let path = if path
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("mrpack"))
                    {
                        path
                    } else {
                        path.with_extension("mrpack")
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.state.export_modpack(path);
                        this.refresh(cx);
                    });
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.state.log(format!("无法打开保存对话框：{error}"));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// 文件 → 打开数据目录(O)…
    ///
    /// The folder is the one holding 游戏/依赖/凭据, i.e. exactly what a user is
    /// looking for when they want to inspect or move the launcher's data.
    fn open_data_folder(&mut self, cx: &mut Context<Self>) {
        self.titlebar_menu = None;
        self.state
            .request_ui(UiRequest::OpenFolder(self.data_root.clone()));
        self.refresh(cx);
    }

    // ---- about ----

    /// The Help → About dialog.
    ///
    /// It carries the title exactly as the title bar draws it, the build's
    /// version and commit, the licence and the project link; nothing else
    /// belongs in it.
    pub(crate) fn about_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.about_open {
            return None;
        }
        let colors = theme::colors(cx);
        // The dialog owns the keyboard while it is open.
        focus::reset(cx);
        const GITHUB: &str = "https://github.com/Aotium/AotiumDesktop";
        // Where a reader goes next: the issue tracker for what just broke, the
        // newest CI build for what is not released yet.
        const ISSUES: &str = "https://github.com/Aotium/AotiumDesktop/issues";
        const NIGHTLY: &str = "https://nightly.link/Aotium/AotiumDesktop/workflows/ci/main";
        let link = about_link("about-github", GITHUB, GITHUB, colors, cx);
        // The commit hash sends the reader to that very commit, so an About
        // dialog copied into a bug report always identifies the build.
        let commit_url = format!("{GITHUB}/commit/{COMMIT}");
        let commit_link = about_link("about-commit", COMMIT, &commit_url, colors, cx);
        let body = div()
            .v_flex()
            .gap(px(space::MD))
            .p(px(space::XL))
            .rounded(px(radius::MD))
            .bg(rgb(colors.surface))
            .border(px(stroke::THIN))
            .border_color(rgb(colors.border_default))
            .w(px(layout::DIALOG))
            .child(titlebar_label(colors, "Aotium Desktop"))
            .child(
                div()
                    .h_flex()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child(format!("版本：{}（", env!("CARGO_PKG_VERSION")))
                    .child(commit_link)
                    .child("）"),
            )
            .child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child("GPL-3.0-or-later"),
            )
            .child(link)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .h_flex()
                            .gap(px(space::SM))
                            .child(button("报告缺陷", cx, |this: &mut Launcher, cx| {
                                this.state
                                    .request_ui(UiRequest::OpenBrowser(ISSUES.to_string()));
                                this.refresh(cx);
                            }))
                            .child(button("最新构建", cx, |this: &mut Launcher, cx| {
                                this.state
                                    .request_ui(UiRequest::OpenBrowser(NIGHTLY.to_string()));
                                this.refresh(cx);
                            })),
                    )
                    .child(button("关闭", cx, |this: &mut Launcher, cx| {
                        this.close_about(cx);
                    })),
            );
        // Deferred with a higher priority than the sidebar's floating layer:
        // in overlay mode that layer is deferred too, and a plain child of the
        // root would be painted under it.
        Some(
            deferred(
                div()
                    .id("about-scrim")
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba(colors.backdrop))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, _| {}))
                    .on_mouse_down(MouseButton::Right, cx.listener(|_, _, _, _| {}))
                    .child(body),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

/// Drops the presentation wrapper that gpui-component's root plugin installs.
///
/// That plugin wraps every window in `WindowBorder`, whose 20 px shadow margin
/// is painted solid black on X11 surfaces that do not blend ARGB. The app draws
/// its own title bar and edge resize strips, so this plugin renders the
/// application view directly instead. The overlays that come with that
/// plugin's notification and dialog layers are unused by Aotium; inline
/// context menus live in the app view, and truncation tooltips use GPUI's
/// per-window tooltip support.
#[cfg(target_os = "linux")]
struct FramePlugin;

#[cfg(target_os = "linux")]
impl Render for FramePlugin {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[cfg(target_os = "linux")]
impl gpui_kit::base::RootPlugin for FramePlugin {
    fn decorate(
        &self,
        _surface: AnyElement,
        root: &gpui_kit::base::Root,
        _window: &mut Window,
        _cx: &mut App,
    ) -> impl IntoElement {
        div().size_full().child(root.view().clone())
    }
}

/// A transparent strip that turns a press on the window edge into a resize.
#[cfg(target_os = "linux")]
fn resize_zone(edge: ResizeEdge, cursor: CursorStyle) -> Div {
    div()
        .cursor(cursor)
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            if !window.is_maximized() {
                window.start_window_resize(edge);
            }
        })
}

/// Edge and corner resize strips drawn above the content.
///
/// `WindowBorder` used to own these, but it also brought the shadow margin that
/// turned into a black frame. Keeping the strips as the last children means a
/// scrollbar or footer sitting against the edge cannot swallow the press.
#[cfg(target_os = "linux")]
fn resize_overlay() -> Div {
    let band = px(5.0);
    let corner = px(10.0);
    div()
        .absolute()
        .inset_0()
        .child(
            resize_zone(ResizeEdge::Top, CursorStyle::ResizeUpDown)
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(band),
        )
        .child(
            resize_zone(ResizeEdge::Bottom, CursorStyle::ResizeUpDown)
                .absolute()
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(band),
        )
        .child(
            resize_zone(ResizeEdge::Left, CursorStyle::ResizeLeftRight)
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .left(px(0.0))
                .w(band),
        )
        .child(
            resize_zone(ResizeEdge::Right, CursorStyle::ResizeLeftRight)
                .absolute()
                .top(px(0.0))
                .bottom(px(0.0))
                .right(px(0.0))
                .w(band),
        )
        .child(
            resize_zone(ResizeEdge::TopLeft, CursorStyle::ResizeUpLeftDownRight)
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size(corner),
        )
        .child(
            resize_zone(ResizeEdge::TopRight, CursorStyle::ResizeUpRightDownLeft)
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .size(corner),
        )
        .child(
            resize_zone(ResizeEdge::BottomLeft, CursorStyle::ResizeUpRightDownLeft)
                .absolute()
                .bottom(px(0.0))
                .left(px(0.0))
                .size(corner),
        )
        .child(
            resize_zone(ResizeEdge::BottomRight, CursorStyle::ResizeUpLeftDownRight)
                .absolute()
                .bottom(px(0.0))
                .right(px(0.0))
                .size(corner),
        )
}

fn main() {
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        // The expanded Unifont is cached next to the downloads: the text system
        // keeps the face for the life of the process, so mapping a file costs
        // far less than holding 14 MB of private pages. Written best-effort
        // before the instance lock is taken, which is safe: the file is only
        // ever published by an atomic rename of a complete copy.
        fonts::install(cx, &Paths::discover().cache());
        // Unifont has bitmap strikes for every UI size; grayscale keeps the
        // glyph edges at 0/255 instead of colour-fringed subpixel samples.
        cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
        // Must be registered after gpui-component, so it wraps (and replaces)
        // the WindowBorder that component's root plugin would install. Linux is
        // where that border adds the unusable shadow margin.
        #[cfg(target_os = "linux")]
        gpui_kit::base::Root::register_plugin::<FramePlugin>(cx, |_, _| FramePlugin);
        let launcher = cx.new(|cx| {
            let mut launcher = Launcher::new(cx);
            launcher.start(cx);
            launcher
        });
        let view = launcher.clone();
        // Client decorations on Linux remove the WM frame; the FramePlugin below
        // keeps component's shadow border from wrapping the app. The surface is
        // opaque, so no compositor alpha is required.
        let window_decorations = if cfg!(target_os = "linux") {
            Some(WindowDecorations::Client)
        } else {
            None
        };
        gpui_kit::open_window(
            WindowOptions {
                // Opens at the smallest size the layout is drawn for: the window
                // is resizable, so anyone who wants more room drags it bigger and
                // the window manager keeps it above this floor.
                window_min_size: Some(size(px(layout::MIN_WIDTH), px(layout::MIN_HEIGHT))),
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(120.0), px(90.0)),
                    size: size(px(layout::MIN_WIDTH), px(layout::MIN_HEIGHT)),
                })),
                window_decorations,
                window_background: WindowBackgroundAppearance::Opaque,
                ..TitleBar::window_options()
            },
            cx,
            move |window, cx| {
                window.set_window_title("Aotium");
                // Without this, keys go nowhere until something is clicked.
                let focus = view.read(cx).focus_handle.clone();
                window.focus(&focus, cx);
                view.clone()
            },
        )
        .expect("failed to open the Aotium window");
    });
}
