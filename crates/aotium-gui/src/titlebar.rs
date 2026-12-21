use super::*;

/// The menu bar entries. Only 文件 has rows so far; the rest open a note.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TitlebarMenu {
    File,
    Run,
    Debug,
    Help,
}

#[derive(Clone, Copy)]
pub(super) enum TitlebarIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// What a custom title-bar button does when clicked.
///
/// `window_control_area` is only advisory on Linux — the X11/Wayland backends
/// ignore their hit-test callback — so the buttons must run the window action
/// themselves instead of leaving it to the platform.
#[derive(Clone, Copy)]
pub(super) enum TitlebarAction {
    Minimize,
    Maximize,
    Close,
}

pub(super) fn titlebar_icon(icon: TitlebarIcon, color: u32) -> impl IntoElement {
    canvas(
        |bounds, _, _| bounds,
        move |bounds, _, window, _| {
            let mut path = PathBuilder::stroke(px(1.5));
            let x = bounds.origin.x;
            let y = bounds.origin.y;
            match icon {
                TitlebarIcon::Minimize => {
                    path.move_to(point(x + px(4.0), y + px(8.0)));
                    path.line_to(point(x + px(12.0), y + px(8.0)));
                }
                TitlebarIcon::Maximize => {
                    path.move_to(point(x + px(4.0), y + px(4.0)));
                    path.line_to(point(x + px(12.0), y + px(4.0)));
                    path.line_to(point(x + px(12.0), y + px(12.0)));
                    path.line_to(point(x + px(4.0), y + px(12.0)));
                    path.close();
                }
                TitlebarIcon::Restore => {
                    // A smaller front square overlapping a back one, the usual
                    // "restore down" mark.
                    path.move_to(point(x + px(6.0), y + px(4.0)));
                    path.line_to(point(x + px(12.0), y + px(4.0)));
                    path.line_to(point(x + px(12.0), y + px(10.0)));
                    path.move_to(point(x + px(4.0), y + px(6.0)));
                    path.line_to(point(x + px(10.0), y + px(6.0)));
                    path.line_to(point(x + px(10.0), y + px(12.0)));
                    path.line_to(point(x + px(4.0), y + px(12.0)));
                    path.close();
                }
                TitlebarIcon::Close => {
                    path.move_to(point(x + px(4.0), y + px(4.0)));
                    path.line_to(point(x + px(12.0), y + px(12.0)));
                    path.move_to(point(x + px(12.0), y + px(4.0)));
                    path.line_to(point(x + px(4.0), y + px(12.0)));
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(color));
            }
        },
    )
    .size(px(16.0))
}

pub(super) fn titlebar_button(
    id: &'static str,
    action: TitlebarAction,
    area: WindowControlArea,
    icon: TitlebarIcon,
    color: u32,
    hover_background: u32,
    cx: &mut Context<Launcher>,
) -> impl IntoElement {
    let mut button = div()
        .id(id)
        .w(TITLE_BAR_HEIGHT)
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(hover_background)));
    // Windows has no public "restore down" call: `zoom_window` always sends
    // SW_MAXIMIZE there. Let the platform's hit-test handle maximize/restore,
    // and run the actions ourselves everywhere else (Linux and macOS expose a
    // real toggle).
    if cfg!(target_os = "windows") && matches!(action, TitlebarAction::Maximize) {
        button = button.window_control_area(area);
    } else {
        button =
            button.on_click(cx.listener(
                move |this: &mut Launcher, _event, window, cx| match action {
                    // Minimizing keeps the launcher alive; closing goes through the
                    // same shutdown path as the blocked screen, so the log and the
                    // settings are written before the process ends.
                    TitlebarAction::Minimize => window.minimize_window(),
                    TitlebarAction::Maximize => window.zoom_window(),
                    TitlebarAction::Close => this.shutdown(cx),
                },
            ));
    }
    button.child(titlebar_icon(icon, color))
}

/// The app name in the title bar.
///
/// Unifont ships one weight, so `font_weight` never changed a pixel here. For a
/// bitmap face the honest bold is a second pass shifted one pixel right: the
/// stems double in width and every edge stays on the device grid, which an
/// emboldened outline could not promise. The characters are laid out one by one
/// with a one pixel gap, because that second pass would otherwise fill the gap
/// between two stems. One device pixel is the whole point here, so it is neither
/// a spacing nor a border token.
pub(super) fn titlebar_label(
    colors: &'static color::Palette,
    text: impl AsRef<str>,
) -> impl IntoElement {
    let text = text.as_ref();
    let letters: Vec<String> = text.chars().map(|letter| letter.to_string()).collect();
    div()
        .h_flex()
        .flex_shrink_0()
        .gap(px(1.0))
        .text_size(px(font::BODY))
        .line_height(relative(font::LINE_HEIGHT_TITLE))
        .text_color(rgb(colors.text_accent))
        .children(letters.into_iter().map(|letter| {
            div()
                .relative()
                .child(letter.clone())
                .child(div().absolute().top(px(0.0)).left(px(1.0)).child(letter))
        }))
}

/// One entry of the menu bar.
///
/// The label carries its mnemonic in parentheses — 文件(F) — and that is also
/// what Alt+F presses.
pub(super) fn titlebar_menu(
    id: &'static str,
    label: impl AsRef<str>,
    colors: &'static color::Palette,
    open: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> Stateful<Div> {
    let label = label.as_ref().to_string();
    div()
        .id(id)
        .h_full()
        .flex()
        .items_center()
        .px(px(space::SM))
        .text_size(px(font::BODY))
        .line_height(relative(font::LINE_HEIGHT_TITLE))
        .text_color(rgb(colors.text_primary))
        .cursor_pointer()
        .bg(rgb(if open { colors.hover } else { colors.canvas }))
        .hover(move |style| style.bg(rgb(colors.hover)))
        .on_click(cx.listener(move |this: &mut Launcher, _event, _window, cx| action(this, cx)))
        .child(label)
}

/// One row of an open title bar menu.
///
/// `enabled` is drawn and behaves: a greyed row still shows why the action is
/// unavailable (its label), but takes neither hover nor press.
pub(super) fn titlebar_menu_row(
    id: &'static str,
    label: impl AsRef<str>,
    enabled: bool,
    colors: &'static color::Palette,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    let label = label.as_ref().to_string();
    let row = div()
        .id(id)
        .h_flex()
        .h(px(layout::CONTROL_HEIGHT))
        .items_center()
        .px(px(space::MD))
        .text_size(px(font::BODY))
        .line_height(relative(font::LINE_HEIGHT_TITLE));
    if !enabled {
        return row.text_color(rgb(colors.text_secondary)).child(label);
    }
    row.text_color(rgb(colors.text_primary))
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(colors.hover)))
        // Press, not click: the root closes an open menu on the same press, and
        // the row has to run before that happens.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut Launcher, _event, _window, cx| action(this, cx)),
        )
        .child(label)
}

/// The dropdown below one menu bar entry.
pub(super) fn titlebar_menu_popup(
    menu: TitlebarMenu,
    colors: &'static color::Palette,
    xfilter_debug: bool,
    cx: &mut Context<Launcher>,
) -> impl IntoElement {
    let mut popup = div()
        .absolute()
        .top(TITLE_BAR_HEIGHT)
        .left(px(0.0))
        .v_flex()
        .bg(rgb(colors.surface))
        .border(px(stroke::THIN))
        .border_color(rgb(colors.border_default))
        .rounded(px(radius::SM))
        .py(px(space::XS));
    popup = match menu {
        TitlebarMenu::File => popup
            .child(titlebar_menu_row(
                "titlebar-menu-import-pack",
                &t!("gui_titlebar_001"),
                true,
                colors,
                cx,
                |this, cx| this.import_modpack(cx),
            ))
            .child(titlebar_menu_row(
                "titlebar-menu-export-pack",
                &t!("gui_titlebar_002"),
                true,
                colors,
                cx,
                |this, cx| this.export_modpack(cx),
            ))
            .child(titlebar_menu_row(
                "titlebar-menu-open-data",
                &t!("gui_titlebar_003"),
                true,
                colors,
                cx,
                |this, cx| this.open_data_folder(cx),
            )),
        TitlebarMenu::Run => popup
            .child(titlebar_menu_row(
                "titlebar-menu-copy-command",
                &t!("gui_titlebar_004"),
                true,
                colors,
                cx,
                |this, cx| {
                    this.chrome.titlebar_menu = None;
                    this.state.request_copy_launch_command();
                    this.refresh(cx);
                },
            ))
            .child(titlebar_menu_row(
                "titlebar-menu-export-script",
                &t!("gui_titlebar_005"),
                true,
                colors,
                cx,
                |this, cx| {
                    this.chrome.titlebar_menu = None;
                    this.export_script(cx);
                },
            )),
        TitlebarMenu::Debug => {
            let popup = popup.child(titlebar_menu_row(
                "titlebar-menu-arthas",
                &t!("gui_titlebar_006"),
                true,
                colors,
                cx,
                |this, cx| this.attach_arthas(cx),
            ));
            // The X11 filter is Linux-only, so this row is compiled in only
            // there: a Windows build has no such menu entry at all, not one
            // that is always greyed.
            #[cfg(target_os = "linux")]
            let popup = popup.child(titlebar_menu_row(
                "titlebar-menu-xfilter-debug",
                &t!("gui_titlebar_008"),
                xfilter_debug,
                colors,
                cx,
                |this, cx| this.launch_and_debug_xfilter(cx),
            ));
            #[cfg(not(target_os = "linux"))]
            let _ = xfilter_debug;
            popup
        }
        TitlebarMenu::Help => popup.child(titlebar_menu_row(
            "titlebar-menu-about",
            &t!("gui_titlebar_007"),
            true,
            colors,
            cx,
            |this, cx| this.open_about(cx),
        )),
    };
    popup
}
