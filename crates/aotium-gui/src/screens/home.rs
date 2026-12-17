//! The main page: version list, details pane and log pane.

use crate::menu::*;
use crate::widgets::*;
use crate::*;

impl Launcher {
    /// The only page a second instance may see.
    ///
    /// Its state machine refuses to drain effects while another launcher owns
    /// the data directory, so the normal pages would look alive but stay empty
    /// (no version list, no downloads). Say that up front instead.
    pub(crate) fn blocked_screen(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let data_root = self
            .settings
            .path
            .parent()
            .map(|root| root.display().to_string())
            .unwrap_or_else(|| self.settings.path.display().to_string());
        div()
            .v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p(px(space::XL))
            .child(
                div().w_full().max_w(px(520.0)).child(panel_fit(
                    colors,
                    &t!("gui_screens_home_001"),
                    div()
                        .v_flex()
                        .gap(px(space::MD))
                        .p(px(space::LG))
                        .child(
                            div()
                                .text_size(px(font::BODY))
                                .text_color(rgb(colors.text_primary))
                                .child(t!("gui_screens_home_002").to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(font::CAPTION))
                                .text_color(rgb(colors.text_secondary))
                                .child(
                                    t!("gui_screens_home_003", data_root = data_root).to_string(),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(font::CAPTION))
                                .text_color(rgb(colors.text_secondary))
                                .child(t!("gui_screens_home_004").to_string()),
                        )
                        .child(div().h_flex().justify_end().child(button(
                            &t!("gui_screens_home_005"),
                            cx,
                            |this, cx| {
                                this.shutdown(cx);
                            },
                        ))),
                )),
            )
    }

    pub(crate) fn kind_color(colors: &'static color::Palette, kind: VersionKind) -> u32 {
        match kind {
            VersionKind::Snapshot => colors.fill_neutral,
            VersionKind::OldBeta | VersionKind::OldAlpha => colors.fill_neutral,
            VersionKind::Release | VersionKind::Unknown => colors.fill_neutral,
        }
    }

    // ---- inline rename ----

    /// The inline name editor, created once and reused for every row.
    ///
    /// The text is pushed into it by [`Launcher::begin_rename`] rather than
    /// bound to the state machine: until Enter (or a click elsewhere) the name
    /// lives only in the field, so a cancelled rename changes nothing.
    fn ensure_rename_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        self.views.rename.input.get_or_create(
            cx,
            |cx| InputState::new(window, cx),
            |this, _input, event: &InputEvent, cx| {
                // Enter is handled by the root key listener, before the focus
                // queue can see the same key and launch the highlighted row.
                // Clicking another row or leaving the window commits, like the
                // desktop's own inline rename.
                if matches!(event, InputEvent::Blur) && this.views.rename.dir.is_some() {
                    this.commit_rename(cx);
                }
            },
        )
    }

    /// Replace `dir`'s label with a text field holding its current name.
    pub(crate) fn begin_rename(
        &mut self,
        dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.ensure_rename_input(window, cx);
        input.update(cx, |state, cx| {
            state.set_value(dir.clone(), window, cx);
            // The whole name is selected, so typing replaces it and the old
            // string stays one Escape away.
            state.select_all(window, cx);
        });
        self.views.rename.dir = Some(dir);
        self.views.rename.focus_input = true;
    }

    /// Apply the field's text, or keep editing when the name is rejected.
    pub(crate) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.views.rename.dir.clone() else {
            return;
        };
        let name = self
            .views
            .rename
            .input
            .get()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        if self.state.rename_version(&dir, &name) {
            // A game started from this window keeps running; its row moved with
            // the folder, so the running marker has to move too.
            let new_name = name.trim();
            if new_name != dir {
                for game in &mut self.chrome.running_games {
                    if game.dir == dir {
                        game.dir = new_name.to_string();
                    }
                }
            }
            self.views.rename.dir = None;
            self.views.rename.focus_back = true;
        } else {
            self.views.rename.focus_input = true;
        }
        self.refresh(cx);
    }

    /// Drop the editor and leave the folder alone.
    pub(crate) fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.views.rename.dir.take().is_some() {
            self.views.rename.focus_back = true;
            self.refresh(cx);
        }
    }

    // ---- main screen ----

    fn header(&self, colors: &'static color::Palette) -> impl IntoElement {
        div()
            .h_flex()
            .items_center()
            .gap(px(space::MD))
            .pb(px(space::XS))
            .child(
                div()
                    .text_size(px(font::TITLE))
                    .line_height(relative(font::LINE_HEIGHT_TITLE))
                    .font_weight(FontWeight(weight::SEMIBOLD))
                    .text_color(rgb(colors.text_primary))
                    .child(t!("gui_screens_home_006").to_string()),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_accent))
                    .child(self.state.library.account.label()),
            )
    }

    fn version_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let title = t!(
            "gui_screens_home_007",
            arg1 = self.state.library.all_versions.len()
        )
        .to_string();
        let weak = cx.entity().downgrade();
        let mut list = div()
            .id("version-list")
            .relative()
            .v_flex()
            .p(px(space::XS))
            // Fill the panel body so right-clicking below the last row still
            // hits this list, not the panel behind it.
            .size_full()
            .min_h(px(0.0))
            .track_scroll(&self.views.home.scroll)
            .overflow_y_scroll();
        // A backdrop sibling, not a parent, of the rows: right-clicking empty
        // space gets only refresh, while a row's own menu can add uninstall.
        // Nesting both context menus made the outer one swallow the row event.
        let blank_weak = weak.clone();
        list = list.child(
            div()
                .id("version-list-blank")
                .absolute()
                .inset_0()
                .context_menu(move |menu, _, _| {
                    menu.item(download_menu_item(blank_weak.clone()))
                        .item(refresh_menu_item(blank_weak.clone()))
                }),
        );

        if self.state.library.all_versions.is_empty() {
            // An empty list says it with the glyph, not a sentence: the blank
            // area's own right-click menu already offers download and refresh.
            list = list.child(empty_mark(colors));
        } else {
            // A large `.minecraft` can hold thousands of versions; only render a
            // page around the selection instead of building every row per frame.
            let total = self.state.library.all_versions.len();
            let cursor = self.state.library.selected.min(total.saturating_sub(1));
            let start = cursor.saturating_sub(60);
            let end = (start + 120).min(total);
            for (index, version) in self
                .state
                .library
                .all_versions
                .iter()
                .enumerate()
                .skip(start)
                .take(end - start)
            {
                let selected = index == self.state.library.selected;
                let broken = !version.has_jar && version.inherits.is_none();
                let running = self
                    .chrome
                    .running_games
                    .iter()
                    .any(|game| game.dir == version.dir);
                let dir = version.dir.clone();
                let editing = self.views.rename.dir.as_deref() == Some(dir.as_str());
                let focused = focus::register_scrolled_row(
                    cx,
                    move |this, cx| {
                        this.state.library.selected = index;
                        this.state.request_launch();
                        this.refresh(cx);
                    },
                    self.views.home.scroll.clone(),
                    // The absolute right-click backdrop is the first child.
                    1 + index - start,
                );

                let mut row = div()
                    .id(format!("version-{index}"))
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
                    .child(
                        div()
                            .w(px(layout::STATUS_DOT))
                            .h(px(layout::STATUS_DOT))
                            .rounded(px(radius::PILL))
                            .bg(rgb(if broken {
                                colors.fill_danger
                            } else if running {
                                colors.fill_running
                            } else {
                                Self::kind_color(colors, version.kind)
                            })),
                    );

                if editing {
                    if let Some(input) = self.views.rename.input.get() {
                        row = row.child(
                            div().flex_1().min_w(px(0.0)).child(
                                Input::new(&input)
                                    .appearance(true)
                                    .text_size(px(font::BODY)),
                            ),
                        );
                    }
                } else {
                    row = row.child(
                        div()
                            .id(format!("version-directory-{}", version.dir))
                            .flex_1()
                            // Version names are directory names and can be
                            // arbitrarily long; without this the row would
                            // refuse to shrink and push the details column
                            // off the window.
                            .min_w(px(0.0))
                            .truncate()
                            .tooltip(full_text_tooltip(version.dir.clone()))
                            .text_size(px(font::BODY))
                            .text_color(rgb(if selected {
                                colors.text_accent
                            } else {
                                colors.text_primary
                            }))
                            .child(version.dir.clone()),
                    );
                }

                // While the name is being edited the row must not react to a
                // click (the input needs it) and the menu is meaningless.
                list = list.child(if editing {
                    row.into_any_element()
                } else {
                    row.cursor_pointer()
                        .hover(move |style| style.bg(rgb(colors.hover)))
                        .on_click(cx.listener(
                            move |this: &mut Launcher, event: &ClickEvent, _window, cx| {
                                this.state.library.selected = index;
                                // Two clicks on one row launch; one click only selects.
                                if event.click_count() > 1 {
                                    this.state.request_launch();
                                }
                                this.refresh(cx);
                            },
                        ))
                        .context_menu({
                            let weak = weak.clone();
                            move |menu, _, _| {
                                let dir = dir.clone();
                                menu.item(launch_menu_item(weak.clone(), dir.clone()))
                                    .item(open_folder_menu_item(weak.clone(), dir.clone()))
                                    .item(rename_menu_item(weak.clone(), dir.clone()))
                                    .item(repair_menu_item(weak.clone(), dir.clone()))
                                    .item(uninstall_menu_item(weak.clone(), dir))
                                    .separator()
                                    .item(refresh_menu_item(weak.clone()))
                            }
                        })
                        .into_any_element()
                });
            }
        }

        panel(colors, title, list, true)
    }

    fn details(&mut self, colors: &'static color::Palette) -> impl IntoElement {
        let mut body = div().v_flex().gap(px(space::XS)).p(px(space::MD));
        let size = self.state.selected_size().map(discover::human_size);
        match self.state.selected_version() {
            Some(version) => {
                body = body
                    .child(field(
                        colors,
                        &t!("gui_screens_home_008"),
                        version.dir.clone(),
                    ))
                    .child(field(
                        colors,
                        &t!("gui_screens_home_009"),
                        version.kind.label().to_string(),
                    ))
                    .child(field(
                        colors,
                        // The pixel face is wider than Unifont was: the English
                        // label no longer fits the label column, and every other
                        // label here is Chinese anyway.
                        &t!("gui_screens_home_010"),
                        if version.aot {
                            t!("gui_screens_home_011").to_string()
                        } else {
                            t!("gui_screens_home_012").to_string()
                        }
                        .to_string(),
                    ))
                    .child(field(
                        colors,
                        &t!("gui_screens_home_013"),
                        version.main_class.clone().unwrap_or_else(|| "—".into()),
                    ))
                    .child(field(
                        colors,
                        &t!("gui_screens_home_014"),
                        size.unwrap_or_else(|| t!("gui_screens_home_015").into()),
                    ));
            }
            None => {
                body = body.child(
                    div()
                        .p(px(space::MD))
                        .text_size(px(font::BODY))
                        .text_color(rgb(colors.text_secondary))
                        .child(t!("gui_screens_home_016").to_string()),
                );
            }
        }
        panel_fit(colors, t!("gui_screens_home_017").to_string(), body)
    }

    fn log_panel(
        &mut self,
        colors: &'static color::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        log_pane(
            colors,
            cx,
            LogPane::Home,
            "log",
            &t!("gui_screens_home_018"),
            &self.state.feed.log,
            &mut self.views.home.log,
        )
    }

    pub(crate) fn main_screen(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        div()
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::MD))
            .child(self.header(colors))
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .items_stretch()
                    .min_h(px(0.0))
                    .gap(px(space::MD))
                    .child(self.version_list(cx))
                    .child(
                        div()
                            .v_flex()
                            .w(px(layout::DETAILS))
                            // Pinned: the list to its left gives up width first,
                            // so every value in this column starts at the same
                            // offset no matter how long a version id is.
                            .flex_shrink_0()
                            // Same reason as the panels: a long value may not
                            // widen this column past the width it was given.
                            .min_w(px(0.0))
                            .h_full()
                            .min_h(px(0.0))
                            .child(self.details(colors)),
                    ),
            )
            // The log is a full-width strip under both columns: its lines are
            // paths, which need the room far more than the detail column does.
            .child(
                // Folded, the strip drops to the height of its own heading.
                if self.views.home.log.collapsed() {
                    div().child(self.log_panel(colors, cx))
                } else {
                    div().h(px(150.0)).child(self.log_panel(colors, cx))
                },
            )
            .child({
                let footer = footer_bar(colors, &self.state.feed.status)
                    // Training is voluntary: it costs a game start and a cache
                    // the size of the client, and has to be redone after a Java
                    // upgrade, so it never happens behind the player's back.
                    .child(button(
                        &t!("gui_screens_home_019"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.start_aot_training();
                            this.refresh(cx);
                        },
                    ))
                    .child(primary_button(
                        &t!("gui_screens_home_020"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.request_launch();
                            this.refresh(cx);
                        },
                    ));
                // Folded, the log heading's rule is the only line above the
                // footer, and it sits the same 8 px under the text it did before
                // folding. Drawing the footer's border too would make it two.
                if self.views.home.log.collapsed() {
                    footer.border_t(px(0.0))
                } else {
                    footer
                }
            })
    }

    // ---- uninstall confirmation ----

    pub(crate) fn uninstall_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = theme::colors(cx);
        // Only over the list the confirmation is about; switching screens drops
        // the question instead of leaving it floating on top of unrelated ones.
        if self.state.nav.screen != Screen::Main {
            return None;
        }
        let (dir, dependents, size) = self.state.uninstall_plan()?;
        // The confirmation owns the keyboard while it is open.
        focus::reset(cx);
        let mut body = div()
            .v_flex()
            .gap(px(space::MD))
            .p(px(space::XL))
            .rounded(px(radius::MD))
            .bg(rgb(colors.surface))
            .border(px(stroke::THIN))
            .border_color(rgb(colors.border_default))
            .w(px(layout::DIALOG))
            .child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child(t!("gui_screens_home_021", dir = dir).to_string()),
            )
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(
                        t!(
                            "gui_screens_home_026",
                            dir = dir,
                            arg1 = size.map_or_else(
                                || t!("gui_screens_home_022").to_string(),
                                discover::human_size
                            )
                        )
                        .to_string(),
                    ),
            );
        if !dependents.is_empty() {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.status_warning))
                    .child(
                        t!(
                            "gui_screens_home_027",
                            arg1 = dependents.join(t!("gui_screens_home_023").as_ref())
                        )
                        .to_string(),
                    ),
            );
        }
        body = body.child(
            div()
                .h_flex()
                .gap(px(space::MD))
                .child(danger_button(
                    &t!("gui_screens_home_024"),
                    cx,
                    |this: &mut Launcher, cx| {
                        this.state.request_uninstall();
                        this.refresh(cx);
                    },
                ))
                .child(button(
                    &t!("gui_screens_home_025"),
                    cx,
                    |this: &mut Launcher, cx| {
                        this.state.cancel_uninstall();
                        this.refresh(cx);
                    },
                )),
        );
        // Deferred with a higher priority than the sidebar's floating layer:
        // in overlay mode that layer is deferred too, and a plain child of the
        // root would be painted under it.
        Some(
            deferred(
                div()
                    .id("uninstall-scrim")
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgba(colors.backdrop))
                    // `occlude` is the part that matters: it keeps a stray click
                    // from reaching the footer button underneath and answering
                    // the question by accident. The listener only consumes the
                    // event.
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
