//! Saved sessions: switch, remove and start a new login.

use crate::widgets::*;
use crate::*;

impl Launcher {
    pub(crate) fn accounts_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        // One row per account file: sessions first, offline accounts among them
        // (the list is sorted by player name, not by kind).
        let current = self
            .state
            .library
            .account
            .file()
            .map(|path| path.to_path_buf());
        let mut list = div()
            .id("accounts")
            .v_flex()
            .p(px(space::XS))
            .size_full()
            .min_h(px(0.0))
            .track_scroll(&self.views.accounts.scroll)
            .overflow_y_scroll();
        if self.state.library.accounts.is_empty() {
            list = list.child(empty_mark(colors));
        }
        for (index, account) in self.state.library.accounts.iter().enumerate() {
            let selected = index == self.state.pages.accounts_ui.selected;
            let active = current.as_deref() == Some(account.file.as_path());
            let name = account.name();
            // `application` is `Offline` for an account file with no session.
            let application = account.application.clone();
            let focused = focus::register_scrolled_row(
                cx,
                move |this, cx| {
                    this.state.pages.accounts_ui.selected = index;
                    this.state.pages.accounts_ui.confirm_delete = false;
                    this.state.activate_selected_account();
                    this.refresh(cx);
                },
                self.views.accounts.scroll.clone(),
                index,
            );
            list = list.child(
                div()
                    .id(format!("account-{index}"))
                    .h_flex()
                    .items_center()
                    .gap(px(space::MD))
                    .px(px(space::MD))
                    .py(px(space::SM))
                    .border_b(px(stroke::THIN))
                    .border_color(rgb(if focused {
                        colors.border_focus
                    } else {
                        colors.border_default
                    }))
                    .bg(if selected {
                        rgb(colors.selected)
                    } else if focused {
                        rgb(colors.hover)
                    } else {
                        rgb(colors.canvas)
                    })
                    .min_h(px(layout::ROW_HEIGHT))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(colors.hover)))
                    .on_click(cx.listener(
                        move |this: &mut Launcher, event: &ClickEvent, _window, cx| {
                            this.state.pages.accounts_ui.selected = index;
                            this.state.pages.accounts_ui.confirm_delete = false;
                            // Double click switches to the account, like the 切换 button.
                            if event.click_count() > 1 {
                                this.state.activate_selected_account();
                            }
                            this.refresh(cx);
                        },
                    ))
                    .child(
                        div()
                            .w(px(layout::STATUS_DOT))
                            .h(px(layout::STATUS_DOT))
                            .rounded(px(radius::PILL))
                            .bg(rgb(if active {
                                colors.fill_primary
                            } else {
                                colors.text_secondary
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(font::BODY))
                            .text_color(rgb(if active {
                                colors.text_accent
                            } else {
                                colors.text_primary
                            }))
                            .child(name),
                    )
                    .child(
                        div()
                            .text_size(px(font::CAPTION))
                            .text_color(rgb(colors.text_secondary))
                            .child(application),
                    ),
            );
        }

        let confirm = if self.state.pages.accounts_ui.confirm_delete {
            t!("gui_screens_accounts_001").to_string()
        } else {
            t!("gui_screens_accounts_002").to_string()
        };

        div()
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::MD))
            .child(screen_title(colors, &t!("gui_screens_accounts_003")))
            .child(panel(
                colors,
                &t!(
                    "gui_screens_accounts_004",
                    arg1 = self.state.library.accounts.len()
                ),
                list,
                true,
            ))
            .child(
                footer_bar(colors, confirm)
                    .child(primary_button(
                        &t!("gui_screens_accounts_005"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.activate_selected_account();
                            this.refresh(cx);
                        },
                    ))
                    .child(danger_button(
                        &t!("gui_screens_accounts_006"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.remove_selected_account();
                            this.refresh(cx);
                        },
                    ))
                    .child(button(
                        &t!("gui_screens_accounts_007"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.open_login();
                            this.refresh(cx);
                        },
                    )),
            )
    }
}
