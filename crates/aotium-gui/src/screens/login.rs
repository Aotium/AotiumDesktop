//! The login flow: identity choice, device code and waiting.

use crate::widgets::*;
use crate::*;

impl Launcher {
    pub(crate) fn login_screen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = theme::colors(cx);
        let mut body = div().v_flex().gap(px(space::MD)).p(px(space::LG));
        let hint: String;

        match self.state.pages.login.step.clone() {
            LoginStep::Choose => {
                let chosen = self.state.pages.login.choice;
                for (index, title, subtitle) in [
                    (
                        0usize,
                        t!("gui_screens_login_001").to_string(),
                        t!("gui_screens_login_002").to_string(),
                    ),
                    (
                        1,
                        t!("gui_screens_login_003").to_string(),
                        t!("gui_screens_login_004").to_string(),
                    ),
                    (
                        2,
                        t!("gui_screens_login_005").to_string(),
                        t!("gui_screens_login_006").to_string(),
                    ),
                ] {
                    body = body.child(choice_row(
                        title,
                        subtitle,
                        chosen == index,
                        cx,
                        move |this: &mut Launcher, cx| {
                            this.state.pages.login.choice = index;
                            this.state.confirm_login_choice();
                            this.refresh(cx);
                        },
                    ));
                }
                body = body.child(div().h_flex().gap(px(space::MD)).child(button(
                    &t!("gui_screens_login_007"),
                    cx,
                    |this: &mut Launcher, cx| {
                        this.state.close_login();
                        this.refresh(cx);
                    },
                )));
                hint = t!("gui_screens_login_008").to_string();
            }
            LoginStep::AppId => {
                let input = self.ensure_app_id(window, cx);
                // The overlay is rebuilt on every open while the entity keeps
                // its text, so the field is pulled back to the state machine.
                self.sync_login_input(&input, &self.state.pages.login.app_id.clone(), window, cx);
                let mut list = div().v_flex().gap(px(space::XS));
                if let Some(error) = &self.state.pages.login.app_ids_error {
                    list = list.child(
                        div()
                            .p(px(space::MD))
                            .text_size(px(font::BODY))
                            .text_color(rgb(colors.status_danger))
                            .child(error.clone()),
                    );
                }
                for (index, entry) in self
                    .state
                    .pages
                    .login
                    .app_ids
                    .clone()
                    .into_iter()
                    .enumerate()
                {
                    list = list.child(choice_row(
                        entry.label().to_string(),
                        entry.client_id().to_string(),
                        index == self.state.pages.login.app_id_choice,
                        cx,
                        move |this: &mut Launcher, cx| {
                            this.state.start_saved_app_id(index);
                            this.refresh(cx);
                        },
                    ));
                }
                body = body
                    .child(
                        div()
                            .p(px(space::MD))
                            .text_size(px(font::BODY))
                            .text_color(rgb(colors.text_secondary))
                            .child(t!("gui_screens_login_009").to_string()),
                    )
                    .child(
                        Input::new(&input)
                            .appearance(true)
                            .text_size(px(font::BODY)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .gap(px(space::MD))
                            .child(primary_button(
                                &t!("gui_screens_login_010"),
                                cx,
                                |this: &mut Launcher, cx| {
                                    this.state.confirm_login_app_id();
                                    this.refresh(cx);
                                },
                            ))
                            .child(button(
                                &t!("gui_screens_login_011"),
                                cx,
                                |this: &mut Launcher, cx| {
                                    this.state.back_to_login_choice();
                                    this.refresh(cx);
                                },
                            )),
                    )
                    .child(list);
                hint = t!("gui_screens_login_012").to_string();
            }
            LoginStep::OfflineName => {
                let input = self.ensure_offline_name(window, cx);
                self.sync_login_input(
                    &input,
                    &self.state.pages.login.offline_name.clone(),
                    window,
                    cx,
                );
                let allow_any = self.state.pages.login.offline_any;
                body = body
                    .child(
                        div()
                            .p(px(space::MD))
                            .text_size(px(font::BODY))
                            .text_color(rgb(colors.text_secondary))
                            .child(t!("gui_screens_login_013").to_string()),
                    )
                    .child(
                        Input::new(&input)
                            .appearance(true)
                            .text_size(px(font::BODY)),
                    )
                    .child(checkbox(
                        &t!("gui_screens_login_014"),
                        allow_any,
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.toggle_offline_any();
                            this.refresh(cx);
                        },
                    ));
                if let Some(error) = &self.state.pages.login.offline_error {
                    body = body.child(
                        div()
                            .text_size(px(font::BODY))
                            .text_color(rgb(colors.status_danger))
                            .child(error.clone()),
                    );
                }
                body = body.child(
                    div()
                        .h_flex()
                        .gap(px(space::MD))
                        .child(primary_button(
                            &t!("gui_screens_login_015"),
                            cx,
                            |this: &mut Launcher, cx| {
                                this.state.confirm_offline_login();
                                this.refresh(cx);
                            },
                        ))
                        .child(button(
                            &t!("gui_screens_login_016"),
                            cx,
                            |this: &mut Launcher, cx| {
                                this.state.back_to_login_choice();
                                this.refresh(cx);
                            },
                        )),
                );
                hint = t!("gui_screens_login_017").to_string();
            }
            LoginStep::Waiting { user_code, url } => {
                let ready = !user_code.is_empty() && !url.is_empty();
                body = body.child(if ready {
                    div()
                        .v_flex()
                        .gap(px(space::MD))
                        .child(field(colors, &t!("gui_screens_login_018"), url.clone()))
                        .child(
                            div()
                                .mt(px(space::MD))
                                .text_size(px(font::DISPLAY))
                                .line_height(relative(font::LINE_HEIGHT_DISPLAY))
                                .text_color(rgb(colors.text_accent))
                                .font_weight(FontWeight(weight::BOLD))
                                .child(user_code.clone()),
                        )
                        .child(
                            div()
                                .h_flex()
                                .gap(px(space::MD))
                                .child(button(&t!("gui_screens_login_019"), cx, {
                                    let url = url.clone();
                                    move |this: &mut Launcher, cx| {
                                        this.state.request_ui(UiRequest::Copy {
                                            text: url.clone(),
                                            warning: None,
                                        });
                                        this.refresh(cx);
                                    }
                                }))
                                .child(button(&t!("gui_screens_login_020"), cx, {
                                    let url = url.clone();
                                    move |this: &mut Launcher, cx| {
                                        this.state.request_ui(UiRequest::OpenBrowser(url.clone()));
                                        this.refresh(cx);
                                    }
                                }))
                                .child(button(&t!("gui_screens_login_021"), cx, {
                                    let code = user_code.clone();
                                    move |this: &mut Launcher, cx| {
                                        this.state.request_ui(UiRequest::Copy {
                                            text: code.clone(),
                                            warning: None,
                                        });
                                        this.refresh(cx);
                                    }
                                })),
                        )
                        .into_any_element()
                } else {
                    div()
                        .p(px(space::MD))
                        .text_size(px(font::BODY))
                        .text_color(rgb(colors.text_secondary))
                        .child(t!("gui_screens_login_022").to_string())
                        .into_any_element()
                });
                hint = t!("gui_screens_login_023").to_string();
            }
            LoginStep::Done { player, .. } => {
                body = body.child(
                    div()
                        .text_size(px(font::BODY))
                        .text_color(rgb(colors.text_accent))
                        .child(t!("gui_screens_login_024", player = player).to_string()),
                );
                hint = t!("gui_screens_login_025").to_string();
            }
            LoginStep::Failed(reason) => {
                body = body.child(
                    div()
                        .p(px(space::MD))
                        .text_size(px(font::BODY))
                        .text_color(rgb(colors.status_danger))
                        .child(t!("gui_screens_login_026", reason = reason).to_string()),
                );
                hint = t!("gui_screens_login_027").to_string();
            }
        }

        div()
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::MD))
            .child(screen_title(colors, &t!("gui_screens_login_028")))
            .child(panel(colors, &t!("gui_screens_login_029"), body, true))
            .child(footer_bar(colors, &hint).child(button(
                &t!("gui_screens_login_030"),
                cx,
                |this: &mut Launcher, cx| {
                    this.state.close_login();
                    this.refresh(cx);
                },
            )))
    }

    /// Keep a login text field in step with the state machine.
    ///
    /// The state is cleared when the overlay opens, but the input entity keeps
    /// whatever was typed last time; without this the field would show (and
    /// then submit) a stale id. Typing keeps both sides equal, so this only
    /// ever writes when the two disagree.
    fn sync_login_input(
        &self,
        input: &Entity<InputState>,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if input.read(cx).value().as_ref() != value {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    /// The offline-name field on the login screen, created once.
    fn ensure_offline_name(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        self.views.login.offline.get_or_create(
            cx,
            |cx| InputState::new(window, cx).placeholder(t!("gui_screens_login_031").to_string()),
            |this: &mut Launcher, state: Entity<InputState>, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.state.set_login_offline_name(&text);
                    }
                    _ => return,
                }
                this.refresh(cx);
            },
        )
    }

    /// The custom-client-id field on the login screen, created once.
    fn ensure_app_id(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        self.views.login.app_id.get_or_create(
            cx,
            |cx| InputState::new(window, cx).placeholder("Azure app id"),
            |this: &mut Launcher, state: Entity<InputState>, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.state.set_login_app_id(&text);
                    }
                    _ => return,
                }
                this.refresh(cx);
            },
        )
    }
}
