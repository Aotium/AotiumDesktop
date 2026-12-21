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

#[macro_use]
extern crate rust_i18n;

rust_i18n::i18n!("../../data/languages", fallback = "zh_cn");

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
mod views;
mod widgets;

pub(crate) use gpui_kit::prelude::StatefulInteractiveElement;
use titlebar::*;

pub(crate) use loading::LoadingKey;

/// The commit this binary was built from, stamped by `build.rs`: seven hex
/// digits, suffixed `-dirty` when the checkout had uncommitted changes, or
/// `unknown` when the build found neither a named commit nor a `git` checkout.
const COMMIT: &str = env!("AOTIUM_BUILD_COMMIT");

/// The parts of the launcher that live as long as the process, not the screen.
///
/// Workers, the instance lock and the log file are set up once and then only
/// read; keeping them together means a screen handler never has to know how a
/// worker is started.
struct Shell {
    /// The async client every request goes through, with the project user agent.
    client: reqwest::Client,
    /// The blocking client for work that runs on a plain thread (Modrinth icons,
    /// the skin texture): GPUI's executor is not a Tokio runtime.
    blocking_client: reqwest::blocking::Client,
    /// Held for the life of the window: two instances sharing `data/` would race
    /// on the log, the cache and the version tree. Never read — the lock lives on
    /// the open handle, and dropping the field would release it.
    _instance: Option<instance::InstanceLock>,
    /// True when another launcher owns the data directory: nothing else may
    /// write to it, so only quitting works.
    blocked: bool,
    /// Every background worker's channel, drained in one place.
    tasks: tasks::Tasks,
    /// Delayed-show / minimum-visible state for network-backed lists.
    loading: loading::LoadingGates,
    /// One pending presentation wakeup, so timers do not pile up.
    loading_wake: Option<Instant>,
    /// `data/logs/aotium.log`; `None` once a write failed, so a full disk does
    /// not fail again on every frame.
    log_file: Option<logfile::LogFile>,
}

/// The directories this window uses, read straight from [`Paths`].
///
/// The state machine keeps its own copy in `state.env`; both come from the same
/// [`Paths`], so they cannot drift the way hand-passed arguments did.
struct GuiPaths {
    /// `data/`.
    root: std::path::PathBuf,
    /// `data/cache`.
    cache: std::path::PathBuf,
    /// `data/dependencies/java`.
    runtimes: std::path::PathBuf,
    /// `data/dependencies`.
    dependencies: std::path::PathBuf,
}

/// `data/config.toml` and the value last written to it.
///
/// Keeping the last written value next to the path it was written to is what
/// lets a repaint that changes nothing skip the write.
struct SettingsFile {
    path: std::path::PathBuf,
    saved: aotium_core::settings::Settings,
}

/// The whole window: state machine, environment, and the handles that draw it.
///
/// Seven fields, one per reason the launcher changes. Per-screen handles live in
/// [`views::Views`]; anything that only exists while a window does belongs
/// there, not here.
struct Launcher {
    /// The state machine. Everything a user can do, and everything a worker
    /// reports, goes through this; this crate only draws it.
    state: State,
    /// Process-lifetime infrastructure.
    shell: Shell,
    /// Where files live. Read from the same [`Paths`] the state machine used.
    paths: GuiPaths,
    /// The settings file and its last written value.
    settings: SettingsFile,
    /// Scroll handles, text fields, sliders and caches, grouped per screen.
    views: views::Views,
    /// Window chrome: sidebar, title bar, dialogs, running games.
    chrome: views::Chrome,
    /// Keyboard focus.
    focus: views::FocusState,
}

impl Launcher {
    fn new(cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let data = Paths::discover();
        // Load the settings before anything else so every message emitted during
        // startup is already in the chosen language.
        let settings_path = aotium_core::settings::Settings::path(data.root());
        let cache_dir = data.cache();
        let (settings, error) = aotium_core::settings::load(&settings_path);
        rust_i18n::set_locale(settings.language.code());
        // A fresh install has no `data/` tree at all. Create it before scanning,
        // and point MDT at its portable cache before any worker starts.
        let mut startup_notes = Vec::new();
        if let Err(error) = data.ensure() {
            startup_notes
                .push(t!("gui_main_001", arg1 = data.root().display(), error = error).to_string());
        }
        // Take the lock before anything else touches `data/`.
        let instance = match instance::acquire(data.root()) {
            Ok(lock) => Some(lock),
            Err(error) => {
                startup_notes.push(t!("gui_main_002", error = error).to_string());
                None
            }
        };
        let blocked = instance.is_none();
        let cache = match data.adopt_vendor_cache() {
            Ok(cache) => Some(cache),
            Err(error) => {
                startup_notes.push(
                    t!("gui_main_003", arg1 = data.cache().display(), error = error).to_string(),
                );
                None
            }
        };
        // One `Paths`, one `Env`: the state machine and this window read their
        // directories from the same place instead of being handed copies.
        let mut env = aotium_core::app::Env::from_paths(&data);
        // Only a cache inside our own tree is ours to prune: an `MDT_HOME`
        // pointing elsewhere may be shared with another launcher.
        env.cache = cache.filter(|cache| cache.starts_with(data.root()));
        let mut state = State::with_env(
            env,
            discover::scan(data.game().as_path()),
            accounts::list(&data.accounts()),
        );
        state.set_dependencies(data.dependencies());
        state.config.launch_options.fastmenu_agent = Some(data.cache().join("fastmenu-agent.jar"));
        // The state machine starts from the built-in launch defaults; the file
        // is what the user keeps their heap and window size in, so apply it here.
        state.config.launch_options.memory_mb = settings.memory_mb;
        state.config.launch_options.width = settings.window_width;
        state.config.launch_options.height = settings.window_height;
        let theme = settings.theme;
        let accent = settings.accent.clone();
        // The picker opens on the kind filter last used; the list itself is
        // fetched later, and `apply_filter` honours this value when it arrives.
        state.pages.download.filter = settings.download_filter;
        #[cfg(target_os = "linux")]
        {
            state.config.launch_options.disable_sandbox = settings.disable_sandbox;
            state.config.launch_options.disable_xfilter = settings.disable_xfilter;
            state.config.launch_options.sandbox_helper = std::env::current_exe().ok();
        }
        state.config.settings = settings;
        // Apply the persisted scheme before the first frame, then bring back the
        // account the user last switched to.
        theme::set(theme, &accent, cx);
        state.restore_account();
        for note in startup_notes {
            state.log(note);
        }
        if let Some(error) = error {
            state.log(t!("gui_main_004", error = error).to_string());
        }
        let log_file = match logfile::LogFile::open(&data.log_file()) {
            Ok(file) => Some(file),
            Err(error) => {
                state.log(t!("gui_main_005", error = error).to_string());
                None
            }
        };
        // One policy for every request the front-end makes; see `core::http`.
        let client = match aotium_core::http::async_client() {
            Ok(client) => client,
            Err(error) => {
                state.log(t!("gui_main_006", error = error).to_string());
                reqwest::Client::new()
            }
        };
        let icon_client = match aotium_core::http::blocking_client(Duration::from_secs(20)) {
            Ok(client) => client,
            Err(error) => {
                state.log(t!("gui_main_007", error = error).to_string());
                reqwest::blocking::Client::new()
            }
        };
        if blocked {
            state.feed.status = t!("gui_main_008").to_string();
        }
        let settings_saved = state.config.settings.clone();
        let focus_screen = state.nav.screen;
        Self {
            state,
            shell: Shell {
                client,
                blocking_client: icon_client,
                _instance: instance,
                blocked,
                tasks: tasks::Tasks::new(),
                loading: loading::LoadingGates::new(),
                loading_wake: None,
                log_file,
            },
            paths: GuiPaths {
                root: data.root().to_path_buf(),
                cache: cache_dir,
                runtimes: data.runtimes(),
                dependencies: data.dependencies(),
            },
            settings: SettingsFile {
                path: settings_path,
                saved: settings_saved,
            },
            views: views::Views::default(),
            chrome: views::Chrome::default(),
            focus: views::FocusState::new(focus_handle, focus_screen),
        }
    }
}

impl Launcher {
    /// One menu bar entry with its dropdown when it is the open one.
    fn titlebar_menu_entry(
        &self,
        id: &'static str,
        label: impl AsRef<str>,
        menu: TitlebarMenu,
        colors: &'static color::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.chrome.titlebar_menu == Some(menu);
        let mut entry = div().relative().h_full().child(
            titlebar_menu(id, label.as_ref(), colors, open, cx, move |this, cx| {
                this.toggle_titlebar_menu(menu, cx)
            })
            // Windows-style menu tracking: once one menu is open, entering a
            // neighbouring menu button switches to that menu without a click.
            .on_mouse_move(cx.listener(
                move |this: &mut Launcher, _event, _window, cx| {
                    if this.chrome.titlebar_menu.is_some()
                        && this.chrome.titlebar_menu != Some(menu)
                    {
                        this.chrome.titlebar_menu = Some(menu);
                        cx.notify();
                    }
                },
            )),
        );
        if open {
            // The X11 filter row is Linux-only; on other builds the popup has
            // no such entry to decide about.
            let xfilter_debug = {
                #[cfg(target_os = "linux")]
                {
                    self.xfilter_debug_available()
                }
                #[cfg(not(target_os = "linux"))]
                {
                    false
                }
            };
            // Deferred: the menu hangs over the page below, not under it in
            // paint order.
            entry = entry.child(deferred(titlebar_menu_popup(
                menu,
                colors,
                xfilter_debug,
                cx,
            )));
        }
        entry
    }

    /// Toggle a title bar menu.
    fn toggle_titlebar_menu(&mut self, menu: TitlebarMenu, cx: &mut Context<Self>) {
        self.chrome.titlebar_menu = (self.chrome.titlebar_menu != Some(menu)).then_some(menu);
        cx.notify();
    }

    /// Alt+letter, as printed in the menu labels.
    ///
    /// Returns whether the key belonged to the menu bar, so the focus walk never
    /// sees a mnemonic it would otherwise ignore.
    fn on_mnemonic(&mut self, letter: char, cx: &mut Context<Self>) -> bool {
        // An open menu picks its own letters first: 文件 → 打开数据目录(O)…
        match (self.chrome.titlebar_menu, letter) {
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
                self.chrome.titlebar_menu = None;
                self.state.request_copy_launch_command();
                self.refresh(cx);
                return true;
            }
            (Some(TitlebarMenu::Run), 'E') => {
                self.chrome.titlebar_menu = None;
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
            // Linux only: the X11 filter has no other build to debug.
            (Some(TitlebarMenu::Debug), 'L') => {
                #[cfg(target_os = "linux")]
                self.launch_and_debug_xfilter(cx);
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
        self.chrome.titlebar_menu = None;
        self.chrome.about_open = true;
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
        #[cfg(target_os = "linux")]
        let sandbox_warning = self.chrome.sandbox_warning || self.chrome.xfilter_warning;
        #[cfg(not(target_os = "linux"))]
        let sandbox_warning = false;
        self.chrome.about_open || self.state.uninstall_pending() || sandbox_warning
    }

    fn close_about(&mut self, cx: &mut Context<Self>) {
        self.chrome.about_open = false;
        self.refresh(cx);
    }

    /// 运行 → 导出启动脚本(E)…
    ///
    /// Asks the desktop for a place to put it: the file is the player's, and
    /// only they know whether it belongs next to the instance, on the desktop,
    /// or beside the crash report they are about to write.
    fn export_script(&mut self, cx: &mut Context<Self>) {
        let Some(version) = self.state.selected_version() else {
            self.state.log(t!("gui_main_009").to_string());
            cx.notify();
            return;
        };
        let directory = self.state.env.root.join("versions").join(&version.dir);
        let prompt = cx.prompt_for_new_path(&directory, Some(&launch::script_name()));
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
                        this.state
                            .log(t!("gui_main_010", error = error).to_string());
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
        self.chrome.titlebar_menu = None;
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("gui_main_011").into()),
        });
        cx.spawn(async move |this, cx| {
            let answer = match prompt.await {
                Ok(answer) => answer,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.state
                            .log(t!("gui_main_012", error = error).to_string());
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
                        this.state
                            .log(t!("gui_main_013", error = error).to_string());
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
        self.chrome.titlebar_menu = None;
        let Some(version) = self.state.selected_version() else {
            self.state.log(t!("gui_main_014").to_string());
            cx.notify();
            return;
        };
        let directory = self.state.env.root.join("versions").join(&version.dir);
        let suggested = format!("{}.mrpack", version.dir);
        let prompt = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let answer = match prompt.await {
                Ok(answer) => answer,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.state
                            .log(t!("gui_main_015", error = error).to_string());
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
                        this.state
                            .log(t!("gui_main_016", error = error).to_string());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// 文件 → 打开数据目录(O)…
    ///
    /// The folder is the one holding game/dependencies/credentials, i.e. exactly what a user is
    /// looking for when they want to inspect or move the launcher's data.
    fn open_data_folder(&mut self, cx: &mut Context<Self>) {
        self.chrome.titlebar_menu = None;
        self.state
            .request_ui(UiRequest::OpenFolder(self.paths.root.clone()));
        self.refresh(cx);
    }

    // ---- about ----

    /// The Help → About dialog.
    ///
    /// It carries the title exactly as the title bar draws it, the build's
    /// version and commit, the licence and the project link; nothing else
    /// belongs in it.
    pub(crate) fn about_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.chrome.about_open {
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
                    .child(t!("gui_main_017", arg1 = env!("CARGO_PKG_VERSION")).to_string())
                    .child(commit_link)
                    .child(t!("gui_main_018").to_string()),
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
                            .child(button(
                                &t!("gui_main_019"),
                                cx,
                                |this: &mut Launcher, cx| {
                                    this.state
                                        .request_ui(UiRequest::OpenBrowser(ISSUES.to_string()));
                                    this.refresh(cx);
                                },
                            ))
                            .child(button(
                                &t!("gui_main_020"),
                                cx,
                                |this: &mut Launcher, cx| {
                                    this.state
                                        .request_ui(UiRequest::OpenBrowser(NIGHTLY.to_string()));
                                    this.refresh(cx);
                                },
                            )),
                    )
                    .child(button(
                        &t!("gui_main_021"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.close_about(cx);
                        },
                    )),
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
    // Linux sandbox helper: must run before GPUI/Tokio create any threads.
    #[cfg(target_os = "linux")]
    if let Some(code) = aotium_core::sandbox::run_helper_if_requested() {
        std::process::exit(code);
    }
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
                let focus = view.read(cx).focus.handle.clone();
                window.focus(&focus, cx);
                view.clone()
            },
        )
        .detach_and_log_err(cx);
    });
}
