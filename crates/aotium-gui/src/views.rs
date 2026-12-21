//! The window-owned half of the launcher.
//!
//! [`Launcher`] keeps one field per *reason it changes*. Everything a screen only
//! needs while a window exists — scroll handles, lazily created text fields,
//! decoded icons — lives here instead, grouped by the screen that owns it, so a
//! change to one screen touches its own `View` and nothing else.
//!
//! No state-machine state is stored in this module. Which version is installed,
//! what the download worker reported and which screen is on top all belong to
//! `Launcher::state`; these are the handles that draw it.

use super::*;
use crate::screens::mods::fetch_mod_icon;

// ---- lazily created widgets ----

/// A widget that needs a [`Window`] to exist, created on first use and reused.
///
/// Text fields, sliders and their subscriptions were fourteen separate fields
/// with the same four-line create-or-return dance in six places. The widget
/// itself still holds the state; this only remembers that it was made and which
/// subscription keeps it wired.
pub(crate) struct Field<T> {
    entity: Option<Entity<T>>,
    sub: Option<Subscription>,
}

impl<T> Default for Field<T> {
    fn default() -> Self {
        Self {
            entity: None,
            sub: None,
        }
    }
}

impl<T: 'static> Field<T> {
    /// The widget, made on the first call.
    ///
    /// `make` runs inside `cx.new`, so it may capture the window. `on_event`
    /// is subscribed once, at creation; a second call only returns the widget.
    pub(crate) fn get_or_create<E>(
        &mut self,
        cx: &mut Context<Launcher>,
        make: impl FnOnce(&mut Context<T>) -> T,
        on_event: impl Fn(&mut Launcher, Entity<T>, &E, &mut Context<Launcher>) + 'static,
    ) -> Entity<T>
    where
        T: EventEmitter<E>,
        E: 'static,
    {
        if let Some(entity) = &self.entity {
            return entity.clone();
        }
        let entity = cx.new(make);
        self.sub = Some(cx.subscribe(
            &entity,
            move |this: &mut Launcher, view: Entity<T>, event: &E, cx| {
                on_event(this, view, event, cx)
            },
        ));
        self.entity = Some(entity.clone());
        entity
    }

    /// True before the first [`Field::get_or_create`]: the widget does not exist
    /// yet, so draw code shows a placeholder and seeds it afterwards.
    pub(crate) fn is_new(&self) -> bool {
        self.entity.is_none()
    }

    /// Creation is deferred until the screen is drawn; draw code sees `None`
    /// on the very first frame of some overlays and falls back to a placeholder.
    pub(crate) fn get(&self) -> Option<Entity<T>> {
        self.entity.clone()
    }
}

// ---- per-screen views ----

/// Everything a screen owns that a window must exist for.
#[derive(Default)]
pub(crate) struct Views {
    pub(crate) home: HomeView,
    pub(crate) download: DownloadView,
    pub(crate) accounts: AccountsView,
    pub(crate) music: MusicView,
    pub(crate) mods: ModsView,
    pub(crate) modpacks: ModpacksView,
    pub(crate) settings: SettingsView,
    pub(crate) login: LoginView,
    pub(crate) rename: RenameView,
}

#[derive(Default)]
pub(crate) struct HomeView {
    /// The main screen's log pane: scroll handle and follow state.
    pub(crate) log: LogView,
    /// The version list's scroll handle, so keyboard focus can bring the
    /// highlighted row into view.
    pub(crate) scroll: ScrollHandle,
}

#[derive(Default)]
pub(crate) struct AccountsView {
    pub(crate) scroll: ScrollHandle,
}

#[derive(Default)]
pub(crate) struct DownloadView {
    pub(crate) scroll: ScrollHandle,
    /// The install screen's activity pane.
    pub(crate) log: LogView,
    pub(crate) search: Field<InputState>,
    /// The version picker's cursor last seen, so keyboard movement can scroll
    /// it into view without fighting the user's own wheel or drag.
    pub(crate) cursor_seen: usize,
}

#[derive(Default)]
pub(crate) struct MusicView {
    pub(crate) versions_scroll: ScrollHandle,
    pub(crate) tracks_scroll: ScrollHandle,
    /// The audio worker's command side. Its reports live in [`Shell::tasks`],
    /// and the worker starts on the first sound: a launcher that never plays
    /// anything must not open an audio device.
    pub(crate) audio: Option<Sender<audio::Command>>,
    pub(crate) progress: Field<SliderState>,
    pub(crate) volume: Field<SliderState>,
    /// True while the pointer drags the progress bar, so the clock does not
    /// fight the drag by writing the position back into the slider.
    pub(crate) seeking: bool,
    /// The last value written into the progress slider, to skip redundant writes
    /// (each one asks for another frame).
    pub(crate) progress_seen: f32,
}

#[derive(Default)]
pub(crate) struct ModsView {
    pub(crate) scroll: ScrollHandle,
    pub(crate) detail_scroll: ScrollHandle,
    pub(crate) installed_scroll: ScrollHandle,
    pub(crate) log: LogView,
    pub(crate) search: Field<InputState>,
    /// Whether the install-destination dropdown is open.
    pub(crate) instance_menu: bool,
    pub(crate) icons: IconCache,
}

#[derive(Default)]
pub(crate) struct ModpacksView {
    pub(crate) scroll: ScrollHandle,
    pub(crate) detail_scroll: ScrollHandle,
    pub(crate) search: Field<InputState>,
}

#[derive(Default)]
pub(crate) struct SettingsView {
    /// The GitHub proxy field. Kept separate from `state.settings` so typing
    /// only reaches config.toml after "保存".
    pub(crate) github_proxy: Field<InputState>,
    /// The accent hex field; presets and Apply write the canonical value into it.
    pub(crate) accent: Field<InputState>,
    /// A rejected accent input, shown under the swatches until the next apply.
    pub(crate) accent_note: Option<String>,
    /// The heap slider.
    pub(crate) memory: Field<SliderState>,
}

#[derive(Default)]
pub(crate) struct LoginView {
    pub(crate) app_id: Field<InputState>,
    pub(crate) offline: Field<InputState>,
}

/// The inline instance-name editor.
///
/// Created on the first rename and reused for every row; `dir` says which row
/// owns it.
#[derive(Default)]
pub(crate) struct RenameView {
    pub(crate) input: Field<InputState>,
    pub(crate) dir: Option<String>,
    /// While the editor opens the field takes the keyboard; after it closes the
    /// window root gets it back so Tab and Enter navigation keep working.
    pub(crate) focus_input: bool,
    pub(crate) focus_back: bool,
}

// ---- caches ----

/// Decoded Modrinth icons, keyed by CDN URL.
///
/// `None` means the fetch failed; the row then keeps its letter tile instead of
/// retrying every frame.
#[derive(Default)]
pub(crate) struct IconCache {
    icons: HashMap<String, Option<Arc<Image>>>,
    loading: std::collections::HashSet<String>,
}

impl IconCache {
    /// The icon for this URL, if it has arrived.
    pub(crate) fn get(&self, url: &str) -> Option<Arc<Image>> {
        self.icons.get(url)?.clone()
    }

    /// Start a fetch for every hit whose icon is neither decoded nor in flight.
    ///
    /// The blocking client is used because GPUI's executor is not a Tokio
    /// runtime, so reqwest's async client cannot be awaited there. Fetching here
    /// also lets the row keep its letter tile while the request is in flight
    /// instead of showing a blank box.
    pub(crate) fn ensure(
        &mut self,
        client: &reqwest::blocking::Client,
        hits: &[aotium_core::modrinth::SearchHit],
        cx: &mut Context<Launcher>,
    ) {
        for url in hits.iter().filter_map(|hit| hit.icon_url.clone()) {
            if self.icons.contains_key(&url) || !self.loading.insert(url.clone()) {
                continue;
            }
            let client = client.clone();
            let (sender, receiver) = futures::channel::oneshot::channel();
            let thread_url = url.clone();
            std::thread::spawn(move || {
                let _ = sender.send(fetch_mod_icon(&client, &thread_url));
            });
            cx.spawn(async move |this: WeakEntity<Launcher>, cx| {
                let image = receiver.await.ok().flatten();
                let _ = this.update(cx, |this, cx| {
                    let cache = &mut this.views.mods.icons;
                    cache.loading.remove(&url);
                    cache.icons.insert(url, image);
                    cx.notify();
                });
            })
            .detach();
        }
    }
}

// ---- the launcher's own handles ----

/// Window chrome: things drawn around every screen.
#[derive(Default)]
pub(crate) struct Chrome {
    /// The player's skin in the sidebar; empty for an offline account.
    pub(crate) skin: skin::SkinPreview,
    /// Whether the pointer is over the sidebar, for the hover-expanded mode.
    pub(crate) sidebar_hovered: bool,
    /// Last frame's modal state, so the hover state can be reset once a dialog
    /// closes.
    pub(crate) modal_was_open: bool,
    /// The open title bar menu, if one is down.
    pub(crate) titlebar_menu: Option<TitlebarMenu>,
    /// The Help → About dialog is on screen.
    pub(crate) about_open: bool,
    /// The "disable sandbox" warning dialog is on screen (Linux only).
    #[cfg(target_os = "linux")]
    pub(crate) sandbox_warning: bool,
    /// The "disable the X11 filter" warning dialog is on screen (Linux only).
    #[cfg(target_os = "linux")]
    pub(crate) xfilter_warning: bool,
    /// The launcher-owned X11 filter of a debug launch, while it runs.
    #[cfg(target_os = "linux")]
    pub(crate) xfilter_debug: Option<debug::DebugSession>,
    /// Games this window started, in start order; the debug menu attaches to
    /// the newest one that is still running.
    pub(crate) running_games: Vec<debug::GameRun>,
}

/// Who receives navigation keys.
pub(crate) struct FocusState {
    /// Tab returns focus here so text fields cannot swallow the next key;
    /// typing still goes to a clicked field.
    pub(crate) handle: FocusHandle,
    /// Focusing in `open_window`'s callback is too early: the div does not exist
    /// yet and the first draw drops the focus again, so it is retried once the
    /// view has rendered.
    pub(crate) scheduled: bool,
    /// The screen the keyboard focus queue was last built for. A change clears
    /// the highlighted element instead of carrying an index into a new screen.
    pub(crate) screen: Screen,
}

impl FocusState {
    pub(crate) fn new(handle: FocusHandle, screen: Screen) -> Self {
        Self {
            handle,
            scheduled: false,
            screen,
        }
    }
}
