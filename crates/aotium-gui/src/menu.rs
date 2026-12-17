//! Context menu items for the version list.

use super::*;

// ---- context menu items ----

/// Build one menu item that runs `action` against the launcher and repaints.
///
/// The label is drawn here rather than left to `PopupMenuItem::new`, which
/// styles the item with `text_sm()` (0.875 rem = 14 px). The embedded Unifont
/// only carries 16 px and 32 px bitmap strikes, so a 14 px run has no strike to
/// pick and swash falls back to the outline face: grey antialiased edges next
/// to the crisp 16 px text everywhere else. `PopupMenuItem::element` keeps the
/// row, hover, focus and click handling and only asks for the label, so the
/// text can stay at the body size the design tokens define.
fn item(
    label: impl Into<String>,
    weak: WeakEntity<Launcher>,
    action: impl Fn(&mut Launcher) + 'static,
) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |_, _| div().text_size(px(font::BODY)).child(label.clone()))
        .on_click(move |_, _, app| {
            let _ = weak.update(app, |this, cx| {
                action(this);
                this.refresh(cx);
            });
        })
}

/// Like [`item`], for an action that needs the window (creating a text field,
/// for instance).
fn window_item(
    label: impl Into<String>,
    weak: WeakEntity<Launcher>,
    action: impl Fn(&mut Launcher, &mut Window, &mut Context<Launcher>) + 'static,
) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |_, _| div().text_size(px(font::BODY)).child(label.clone()))
        .on_click(move |_, window, app| {
            let _ = weak.update(app, |this, cx| {
                action(this, window, cx);
                this.refresh(cx);
            });
        })
}

/// Point the selection at `dir`, or say why it cannot be acted on.
///
/// A menu belongs to the row it was opened on, not to whatever was selected
/// before the right-click, and a refresh can reorder the list while the menu is
/// open. Both lookups therefore go through the directory, never the index.
fn select_row(this: &mut Launcher, dir: &str, action: &str) -> bool {
    match this
        .state
        .library
        .all_versions
        .iter()
        .position(|version| version.dir == dir)
    {
        Some(index) => {
            this.state.library.selected = index;
            true
        }
        None => {
            this.state
                .log(t!("gui_menu_001", dir = dir, action = action).to_string());
            false
        }
    }
}

pub(crate) fn download_menu_item(weak: WeakEntity<Launcher>) -> PopupMenuItem {
    item(t!("gui_menu_002").to_string(), weak, |this| {
        this.state.open_download()
    })
}

/// Select the row the menu was opened on, then launch it, like a double click.
pub(crate) fn launch_menu_item(weak: WeakEntity<Launcher>, dir: String) -> PopupMenuItem {
    item(t!("gui_menu_003").to_string(), weak, move |this| {
        if !select_row(this, &dir, t!("gui_menu_004").as_ref()) {
            return;
        }
        this.state.request_launch();
    })
}

pub(crate) fn refresh_menu_item(weak: WeakEntity<Launcher>) -> PopupMenuItem {
    item(t!("gui_menu_005").to_string(), weak, |this| {
        this.state.reload()
    })
}

/// Show the instance folder in the desktop's file manager.
///
/// Unlike launch and uninstall there is nothing to select and nothing to
/// confirm: the menu already opened on one row, and the answer is a window the
/// launcher does not own.
pub(crate) fn open_folder_menu_item(weak: WeakEntity<Launcher>, dir: String) -> PopupMenuItem {
    item(t!("gui_menu_006").to_string(), weak, move |this| {
        if !select_row(this, &dir, t!("gui_menu_007").as_ref()) {
            return;
        }
        this.state.request_open_folder();
    })
}

/// Turn the row's name into a text field, Windows-style.
///
/// The editor is inline: the list keeps its layout and the row's label is
/// replaced by an input, so nothing covers the instance underneath.
pub(crate) fn rename_menu_item(weak: WeakEntity<Launcher>, dir: String) -> PopupMenuItem {
    window_item(
        t!("gui_menu_008").to_string(),
        weak,
        move |this, window, cx| {
            if select_row(this, &dir, t!("gui_menu_009").as_ref()) {
                this.begin_rename(dir.clone(), window, cx);
            }
        },
    )
}

/// Check the instance and re-download only the files that are wrong.
///
/// The item belongs to the row menu only: the empty-space menu has no instance
/// to repair, which is why this is not added to the list backdrop.
pub(crate) fn repair_menu_item(weak: WeakEntity<Launcher>, dir: String) -> PopupMenuItem {
    item(t!("gui_menu_010").to_string(), weak, move |this| {
        if !select_row(this, &dir, t!("gui_menu_011").as_ref()) {
            return;
        }
        this.state.start_repair(dir.clone());
    })
}

pub(crate) fn uninstall_menu_item(weak: WeakEntity<Launcher>, dir: String) -> PopupMenuItem {
    item(t!("gui_menu_012").to_string(), weak, move |this| {
        if !select_row(this, &dir, t!("gui_menu_013").as_ref()) {
            return;
        }
        this.state.request_uninstall();
    })
}
