use super::*;

/// A hyperlink inside a dialog: accent coloured, pointer cursor, and on click
/// handed to the host as a browser request.
pub(super) fn about_link(
    id: &'static str,
    label: &str,
    url: &str,
    colors: &'static color::Palette,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let url = url.to_string();
    div()
        .id(id)
        .text_size(px(font::BODY))
        .text_color(rgb(colors.text_accent))
        .cursor_pointer()
        .hover(move |style| style.text_color(rgb(colors.text_accent_hover)))
        .on_click(
            cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                this.state.request_ui(UiRequest::OpenBrowser(url.clone()));
                this.refresh(cx);
            }),
        )
        .child(label.to_string())
        .into_any_element()
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        focus::begin(cx, self.state.nav.screen != self.focus.screen);
        self.focus.screen = self.state.nav.screen;
        if !self.focus.scheduled {
            self.focus.scheduled = true;
            cx.on_next_frame(window, |this, window, cx| {
                window.focus(&this.focus.handle, cx);
            });
        }
        // The editor lives on the main page; navigating away while it is open
        // drops it instead of leaving Enter wired to a hidden row.
        if self.state.nav.screen != Screen::Main && self.views.rename.dir.take().is_some() {
            self.views.rename.focus_back = true;
        }
        // The inline rename editor gets the keyboard once it has been rendered,
        // and hands it back to the root when it closes.
        if std::mem::take(&mut self.views.rename.focus_input) {
            if let Some(input) = self.views.rename.input.get() {
                cx.on_next_frame(window, move |this, window, cx| {
                    if this.views.rename.dir.is_some() {
                        let focus = input.read(cx).focus_handle(cx);
                        window.focus(&focus, cx);
                    }
                });
            }
        }
        if std::mem::take(&mut self.views.rename.focus_back) {
            cx.on_next_frame(window, |this, window, cx| {
                window.focus(&this.focus.handle, cx);
            });
        }
        // The player's skin belongs to the account, so it is refreshed here
        // rather than from a page: every repaint asks the slot to match the
        // current identity, and only an account change starts a render.
        self.ensure_skin_preview(cx);
        // Login is a flow of its own: the sidebar would invite navigating away
        // mid-login, so it only frames the four pages. Render it before the page
        // so its rows come first in the Tab order.
        // Read before `sidebar()` borrows the launcher mutably.
        let overlay_sidebar =
            self.state.config.settings.sidebar_mode == aotium_core::settings::SidebarMode::Overlay;
        let sidebar = (!self.shell.blocked && self.state.nav.screen != Screen::Login)
            .then(|| self.sidebar(cx));
        let body = if self.shell.blocked {
            self.blocked_screen(cx).into_any_element()
        } else {
            match self.state.nav.screen {
                Screen::Main => self.main_screen(cx).into_any_element(),
                Screen::Accounts => self.accounts_screen(cx).into_any_element(),
                Screen::Login => self.login_screen(window, cx).into_any_element(),
                Screen::Download => self.download_screen(window, cx).into_any_element(),
                Screen::Java => self.java_screen(window, cx).into_any_element(),
                Screen::Music => self.music_screen(window, cx).into_any_element(),
                Screen::Mods => self.mods_screen(window, cx).into_any_element(),
                Screen::Settings => self.settings_screen(window, cx).into_any_element(),
            }
        };

        let overlay = self
            .about_overlay(cx)
            .or_else(|| self.uninstall_overlay(cx));
        #[cfg(target_os = "linux")]
        let overlay = overlay
            .or_else(|| self.sandbox_warning_overlay(cx))
            .or_else(|| self.gamescope_warning_overlay(cx));
        let content = div()
            .v_flex()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .child(body);
        let workspace = div()
            .relative()
            .h_flex()
            .flex_1()
            .min_h(px(0.0))
            // No left inset: the sidebar starts at the window edge, so its row
            // highlight has no strip of canvas beside it.
            .pt(px(space::MD))
            .pr(px(space::MD))
            .pb(px(space::MD))
            .gap(px(space::MD));
        // Linux uses client-side decorations and the FramePlugin below to drop
        // component's shadow wrapper. Other platforms keep the normal root,
        // which already has no client border there.
        let root = div()
            .id("root")
            .v_flex()
            .relative()
            .size_full()
            .bg(rgb(colors.canvas))
            // One hairline around the outside, in the same colour as the
            // separators inside.
            .border(px(stroke::THIN))
            .border_color(rgb(colors.border_default))
            .font(theme::text_font())
            .text_size(px(font::BODY))
            .line_height(relative(font::LINE_HEIGHT))
            .text_color(rgb(colors.text_primary))
            .track_focus(&self.focus.handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    // A click anywhere closes an open title bar menu. Rows act on
                    // the mouse-down themselves, so they run before this does.
                    let _ = this.chrome.titlebar_menu.take();
                    this.views.mods.instance_menu = false;
                    // A mouse click leaves keyboard mode; the pointer stays visible.
                    focus::clear(cx);
                }),
            )
            // Skin rotation follows the pointer at the root, so a drag that
            // started on the sidebar preview keeps turning the model after the
            // pointer leaves it. A drag anywhere else finds no armed preview and
            // changes nothing.
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, _cx| {
                this.drag_skin(event.position.x.into(), event.pressed_button);
            }))
            // Leaving the window clears the sidebar hover: an overlay sidebar
            // would otherwise stay expanded over the page while the pointer is
            // somewhere else entirely.
            .on_mouse_exit(cx.listener(|this, _event: &MouseExitEvent, _window, cx| {
                if this.chrome.sidebar_hovered {
                    this.chrome.sidebar_hovered = false;
                    cx.notify();
                }
            }));
        let root = root
            .child(
                div()
                    .h_flex()
                    .h(TITLE_BAR_HEIGHT)
                    .flex_shrink_0()
                    .items_center()
                    .bg(rgb(colors.canvas))
                    .border_b(px(stroke::THIN))
                    .border_color(rgb(colors.border_default))
                    .child(
                        div()
                            .h_flex()
                            .h_full()
                            .items_center()
                            // No gap: each entry's padding is the whole space
                            // between two labels, so the highlight boxes touch.
                            .pl(px(space::MD))
                            // The title keeps the same distance to the first
                            // menu that it has to the window edge.
                            .child(
                                div()
                                    .pr(px(space::MD))
                                    .child(titlebar_label(colors, "Aotium Desktop")),
                            )
                            .child(self.titlebar_menu_entry(
                                "titlebar-menu-file",
                                &t!("gui_render_001"),
                                TitlebarMenu::File,
                                colors,
                                cx,
                            ))
                            .child(self.titlebar_menu_entry(
                                "titlebar-menu-run",
                                &t!("gui_render_002"),
                                TitlebarMenu::Run,
                                colors,
                                cx,
                            ))
                            .child(self.titlebar_menu_entry(
                                "titlebar-menu-debug",
                                &t!("gui_render_003"),
                                TitlebarMenu::Debug,
                                colors,
                                cx,
                            ))
                            .child(self.titlebar_menu_entry(
                                "titlebar-menu-help",
                                &t!("gui_render_004"),
                                TitlebarMenu::Help,
                                colors,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .id("titlebar-drag")
                            .h_flex()
                            .flex_1()
                            .h_full()
                            // X11 and Wayland ignore `window_control_area` for
                            // dragging, so move the window on the mouse-down
                            // like gpui-component's own title bar does. Windows
                            // uses the hit-test area below; its
                            // `start_window_move` is a no-op, so keeping both
                            // paths is safe.
                            .window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(MouseButton::Left, |event, window, _| {
                                // The second press of a double click is the
                                // maximise gesture: grabbing the window for a
                                // move would swallow it.
                                if event.click_count < 2 {
                                    window.start_window_move();
                                }
                            })
                            .on_click(|event, window, _| {
                                if event.click_count() == 2 {
                                    window.zoom_window();
                                }
                            }),
                    )
                    .child(titlebar_button(
                        "titlebar-minimize",
                        TitlebarAction::Minimize,
                        WindowControlArea::Min,
                        TitlebarIcon::Minimize,
                        colors.text_primary,
                        colors.hover,
                        cx,
                    ))
                    .child(titlebar_button(
                        "titlebar-maximize",
                        TitlebarAction::Maximize,
                        WindowControlArea::Max,
                        if window.is_maximized() {
                            TitlebarIcon::Restore
                        } else {
                            TitlebarIcon::Maximize
                        },
                        colors.text_primary,
                        colors.hover,
                        cx,
                    ))
                    .child(titlebar_button(
                        "titlebar-close",
                        TitlebarAction::Close,
                        WindowControlArea::Close,
                        TitlebarIcon::Close,
                        colors.text_primary,
                        colors.hover,
                        cx,
                    )),
            )
            .child(match (sidebar, overlay_sidebar) {
                // Push modes: the sidebar takes its width from the row.
                (Some(sidebar), false) => workspace.child(sidebar.h_full()).child(content),
                // Overlay mode: the row always reserves the collapsed strip, and
                // the sidebar floats above the page (painted after the content,
                // so it covers it) without moving anything.
                (Some(sidebar), true) => workspace
                    .child(
                        div()
                            // The collapsed rail: its content width plus the
                            // divider drawn outside it.
                            .w(px(layout::SIDEBAR_COMPACT + stroke::THIN))
                            .h_full()
                            .flex_shrink_0(),
                    )
                    .child(content)
                    // A full-size layer with the workspace's own padding puts the
                    // sidebar exactly where the flow would have, without
                    // hand-positioned insets (those belong to `layout`, which has
                    // no spacing steps).
                    .child(deferred(
                        // Same insets as the flow (none on the left), and a row
                        // so the floating sidebar keeps its content width
                        // instead of stretching across the layer.
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .h_flex()
                            .pt(px(space::MD))
                            .pr(px(space::MD))
                            .pb(px(space::MD))
                            .child(sidebar.h_full()),
                    )),
                (None, _) => workspace.child(content),
            })
            .children(overlay);
        // Resize strips replace the ones inside component's WindowBorder, which
        // the FramePlugin drops on Linux.
        #[cfg(target_os = "linux")]
        let root = root.child(resize_overlay());
        root
    }
}
