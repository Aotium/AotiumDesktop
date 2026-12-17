//! Sidebar pages and the switch between the screens.

use super::*;
use aotium_core::settings::SidebarMode;

/// The sidebar's pages, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Home,
    Accounts,
    Download,
    Runtimes,
    Music,
    Mods,
    Settings,
}

impl Page {
    const ALL: [Page; 6] = [
        Page::Home,
        Page::Accounts,
        Page::Download,
        Page::Runtimes,
        Page::Music,
        Page::Mods,
    ];

    fn label(self) -> String {
        match self {
            Page::Home => t!("gui_sidebar_001").to_string(),
            Page::Accounts => t!("gui_sidebar_002").to_string(),
            Page::Download => t!("gui_sidebar_003").to_string(),
            Page::Runtimes => t!("gui_sidebar_004").to_string(),
            Page::Music => t!("gui_sidebar_005").to_string(),
            Page::Mods => "Modrinth".to_string(),
            Page::Settings => t!("gui_sidebar_006").to_string(),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Page::Home => "page-home",
            Page::Accounts => "page-accounts",
            Page::Download => "page-download",
            Page::Runtimes => "page-runtimes",
            Page::Music => "page-music",
            Page::Mods => "page-mods",
            Page::Settings => "page-settings",
        }
    }

    /// Which page a screen belongs to; login keeps the page it was opened from.
    fn of(screen: Screen) -> Page {
        match screen {
            Screen::Main | Screen::Login => Page::Home,
            Screen::Accounts => Page::Accounts,
            Screen::Download => Page::Download,
            Screen::Java => Page::Runtimes,
            Screen::Music => Page::Music,
            Screen::Mods => Page::Mods,
            Screen::Settings => Page::Settings,
        }
    }

    /// The icon that stands for this page.
    ///
    /// One per page and no more: the icon is the row's only mark now that the
    /// accent bar is gone, so it has to name the page on its own.
    fn icon(self) -> crate::icons::Icon {
        use crate::icons::Icon;
        match self {
            Page::Home => Icon::Home,
            Page::Accounts => Icon::User,
            Page::Download => Icon::Download,
            Page::Runtimes => Icon::Package,
            Page::Music => Icon::Music,
            Page::Mods => Icon::Blocks,
            Page::Settings => Icon::Settings,
        }
    }

    /// One sidebar row: the page's icon and, unless the sidebar is compact, its
    /// label.
    fn row(
        self,
        picked: bool,
        compact: bool,
        colors: &'static crate::design_tokens::color::Palette,
        cx: &mut Context<Launcher>,
    ) -> impl IntoElement {
        let focused = crate::focus::register_row(cx, move |this, cx| this.navigate(self, cx));
        // The icon keeps the collapsed strip's column in both modes: the strip's
        // content box is `SIDEBAR_COMPACT` wide (the divider is drawn outside
        // that width), so the column is the same. The icon is centred in it,
        // which is where the strip puts it too, so expanding the labels never
        // moves it.
        let icon_column = div()
            .w(px(layout::SIDEBAR_COMPACT))
            .h(px(layout::ICON))
            .flex_shrink_0()
            .h_flex()
            .items_center()
            .justify_center()
            .child(crate::icons::icon(
                self.icon(),
                // The accent bar used to say "you are here" in the theme color
                // and the background color otherwise, which read as a hole in
                // the sidebar. The icon says it instead: muted gray at rest,
                // the accent while the page is the one on screen.
                if picked {
                    colors.text_accent
                } else {
                    colors.text_secondary
                },
            ));
        let row = div()
            .id(self.id())
            .h_flex()
            .items_center()
            .py(px(space::SM))
            .min_h(px(34.0))
            .cursor_pointer()
            .bg(rgb(if focused { colors.hover } else { colors.canvas }))
            .hover(move |style| style.bg(rgb(colors.hover)))
            .child(icon_column);
        // Compact: the column is the whole row. Expanded: the label follows it
        // at the column's edge, so the gap beside the icon is the column's own
        // centring space.
        let row = if compact {
            row
        } else {
            row.pr(px(space::SM)).child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(if picked {
                        colors.text_primary
                    } else {
                        colors.text_secondary
                    }))
                    .font_weight(FontWeight(if picked {
                        weight::SEMIBOLD
                    } else {
                        weight::REGULAR
                    }))
                    .child(self.label()),
            )
        };
        row.on_click(
            cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                this.navigate(self, cx);
            }),
        )
    }
}

impl Launcher {
    /// Switch screens from the sidebar. Clicking the active page is a no-op so
    /// it never resets the screen's own state (a running install, a picker).
    ///
    /// `pub(crate)` because a screen can also send the player to another page:
    /// the download page does it when the reason it is unusable lives elsewhere.
    pub(crate) fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        // Leaving the login overlay by switching pages cancels that flow; every
        // other page keeps its state, which is the point of a sidebar.
        if self.state.nav.screen == Screen::Login {
            self.state.close_login();
        }
        match page {
            Page::Home => self.state.show_main(),
            Page::Accounts => self.state.open_accounts(),
            Page::Download => self.state.open_download(),
            Page::Runtimes => self.state.open_java(),
            Page::Music => self.state.open_music(),
            Page::Mods => self.state.open_mods(),
            Page::Settings => self.state.open_settings(),
        }
        self.refresh(cx);
    }

    pub(crate) fn sidebar(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = theme::colors(cx);
        let active = Page::of(self.state.nav.screen);
        // Full is icons plus names; compact is the icon-only strip; hover and
        // overlay start as the strip and grow while the pointer is over the
        // sidebar (overlay just paints on top instead of pushing the page). The
        // player model needs room, so the strip leaves it out rather than
        // squeezing it to a sliver.
        // A modal owns the window: the sidebar keeps whatever shape it has (so
        // opening a dialog never shifts the page under it) but stops reacting,
        // and its floating layer is drawn under the scrim.
        let modal = self.modal_open();
        if self.chrome.modal_was_open && !modal {
            // The dialog is gone. The pointer may have left the sidebar while it
            // was open, which no hover event reported; the next move fixes this
            // if it is still there.
            self.chrome.sidebar_hovered = false;
        }
        self.chrome.modal_was_open = modal;
        let expanded = match self.state.config.settings.sidebar_mode {
            SidebarMode::Full => true,
            SidebarMode::Compact => false,
            SidebarMode::Hover | SidebarMode::Overlay => self.chrome.sidebar_hovered,
        };
        let compact = !expanded;
        let mut nav = div().v_flex();
        for page in Page::ALL {
            nav = nav.child(page.row(page == active, compact, colors, cx));
        }

        let mut sidebar = div()
            .id("sidebar")
            .v_flex()
            // Expanded, the width is whatever the longest row needs: the strip
            // is as narrow as its text allows, and the rows' own padding is the
            // only margin the highlight gets. `flex_shrink_0` keeps that width
            // when the window is narrow — the page gives way instead.
            .flex_shrink_0()
            // Opaque: in overlay mode the expanded sidebar must hide the page
            // underneath, and canvas is what it would have sat on anyway.
            .bg(rgb(colors.canvas))
            .pt(px(space::XS))
            .gap(px(space::XL))
            .border_r(px(stroke::THIN))
            .border_color(rgb(colors.border_default))
            // Only `Hover` reacts, but tracking it always keeps the state honest
            // when the mode is switched under a stationary pointer.
            .on_hover(
                cx.listener(|this: &mut Launcher, hovered: &bool, _window, cx| {
                    if this.modal_open() {
                        return;
                    }
                    if this.chrome.sidebar_hovered != *hovered {
                        this.chrome.sidebar_hovered = *hovered;
                        cx.notify();
                    }
                }),
            )
            .child(nav)
            // The player's skin fills the gap between the pages and Settings,
            // bottom-aligned so the model stands on the same line whatever the
            // window height. Offline identities have no skin, so the gap stays
            // empty for them.
            .child({
                // No explicit width: the column already stretches its children,
                // and a percentage here would make the sidebar depend on itself.
                let mut slot = div()
                    .flex_1()
                    .min_h(px(0.0))
                    .v_flex()
                    .justify_end()
                    .items_center()
                    .px(px(space::MD))
                    .pb(px(space::SM));
                // The preview never exists in the compact strip: the renderer
                // is stopped for it as well, so there is nothing to draw here.
                if !compact {
                    if let Some(texture) = self.chrome.skin.texture() {
                        // The gap's height depends on the window, so the picture
                        // fills it and keeps its aspect instead of forcing a
                        // size that would push the Settings row down.
                        slot = slot.child(
                            img(texture)
                                .w_full()
                                .h_full()
                                .object_fit(ObjectFit::Contain),
                        );
                    }
                }
                // A press on the slot arms a rotation; the window root follows
                // the pointer from there, so the drag keeps working outside the
                // preview. Only horizontal movement does anything: the camera
                // never pitches, the way the inventory's preview cannot be
                // tipped over either.
                slot.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(
                        |this: &mut Launcher, event: &MouseDownEvent, _window, _cx| {
                            this.begin_skin_drag(event.position.x.into());
                        },
                    ),
                )
            })
            // Settings closes the sidebar: like a preference pane, it belongs
            // below the pages, not among them.
            .child(Page::Settings.row(active == Page::Settings, compact, colors, cx));
        if compact {
            // The icon strip. `SIDEBAR_COMPACT` is its content width, so the
            // 1 px divider sits outside it; inside, 48 px divides into 12 px
            // either side of the 24 px icon, with no half pixel left over.
            sidebar = sidebar.w(px(layout::SIDEBAR_COMPACT + stroke::THIN));
        }
        sidebar
    }
}
