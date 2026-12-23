//! The settings page: preferences the launcher can change about itself.

use crate::widgets::*;
use crate::*;
use aotium_core::settings::{Language, SidebarMode};

impl Launcher {
    /// Create the heap slider once, seeded from the saved `-Xmx`.
    ///
    /// Values are in GiB because that is what a player thinks in; the state
    /// machine and the settings file keep MiB.
    fn ensure_memory_slider(&mut self, cx: &mut Context<Self>) -> Entity<SliderState> {
        let min = aotium_core::settings::Settings::MIN_MEMORY_MB as f32 / 1024.0;
        let max = aotium_core::settings::Settings::MAX_MEMORY_MB as f32 / 1024.0;
        let start = self.state.config.settings.memory_mb as f32 / 1024.0;
        // A slider needs no window, so the field's create path takes one anyway
        // to keep every lazily created widget on the same helper.
        self.views.settings.memory.get_or_create(
            cx,
            |_| {
                SliderState::new()
                    .min(min)
                    .max(max)
                    .step(0.5)
                    .default_value(start)
            },
            |this: &mut Launcher, _state: Entity<SliderState>, event: &SliderEvent, cx| {
                let gib = match event {
                    SliderEvent::Change(value) | SliderEvent::Release(value) => match value {
                        SliderValue::Single(gib) => *gib,
                        SliderValue::Range(start, _) => *start,
                    },
                };
                // The slider cannot leave the range, but a half-GiB step is not
                // guaranteed to land on a whole MiB once it is converted.
                let megabytes = ((gib * 1024.0).round() as u32).clamp(
                    aotium_core::settings::Settings::MIN_MEMORY_MB,
                    aotium_core::settings::Settings::MAX_MEMORY_MB,
                );
                if this.state.config.settings.memory_mb == megabytes {
                    return;
                }
                this.state.config.settings.memory_mb = megabytes;
                // `launch_options` is the copy the launcher passes to the JVM,
                // so it has to follow or the slider would not reach `-Xmx`.
                this.state.config.launch_options.memory_mb = megabytes;
                this.refresh(cx);
            },
        )
    }

    /// Create the GitHub proxy field once, seeded from the saved value.
    fn ensure_github_proxy(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let saved = self.state.config.settings.github_proxy.clone();
        let fresh = self.views.settings.github_proxy.is_new();
        let state = self.views.settings.github_proxy.get_or_create(
            cx,
            |cx| {
                InputState::new(window, cx).placeholder(t!("gui_screens_settings_001").to_string())
            },
            |this: &mut Launcher, _state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.refresh(cx);
                }
            },
        );
        if fresh {
            state.update(cx, |state, cx| state.set_value(saved, window, cx));
        }
        state
    }

    /// Create the accent hex field once, seeded from the saved value.
    fn ensure_accent_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let saved = self.state.config.settings.accent.clone();
        let fresh = self.views.settings.accent.is_new();
        let state = self.views.settings.accent.get_or_create(
            cx,
            |cx| InputState::new(window, cx).placeholder(theme::default_hex()),
            |_this: &mut Launcher, _state: Entity<InputState>, _event: &InputEvent, _cx| {},
        );
        if fresh {
            state.update(cx, |state, cx| state.set_value(saved, window, cx));
        }
        state
    }

    /// Validate and apply one accent value, optionally writing the canonical
    /// form back into the text field.
    fn apply_accent(&mut self, value: &str, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(hex) = aotium_core::settings::normalize_accent_hex(value) else {
            self.views.settings.accent_note =
                Some(t!("gui_screens_settings_002", arg1 = theme::default_hex()).to_string());
            cx.notify();
            return;
        };
        self.views.settings.accent_note = None;
        self.state.config.settings.accent = hex.clone();
        theme::set(self.state.config.settings.theme, &hex, cx);
        if let (Some(window), Some(input)) = (window, self.views.settings.accent.get()) {
            input.update(cx, |state, cx| state.set_value(hex, window, cx));
        }
        // Persist the new accent through the usual settings path.
        self.refresh(cx);
    }

    pub(crate) fn settings_screen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = theme::colors(cx);
        let dark = gpui_kit::component::Theme::global(cx).is_dark();
        let current = if dark {
            t!("gui_screens_settings_003").to_string()
        } else {
            t!("gui_screens_settings_004").to_string()
        };
        let toggle_label = if dark {
            t!("gui_screens_settings_005").to_string()
        } else {
            t!("gui_screens_settings_006").to_string()
        };
        let next = if dark {
            aotium_core::settings::Theme::Light
        } else {
            aotium_core::settings::Theme::Dark
        };
        let proxy = self.ensure_github_proxy(window, cx);
        let accent_input = self.ensure_accent_input(window, cx);
        let accent_value = self.state.config.settings.accent.clone();
        let accent_note = self.views.settings.accent_note.clone();
        let heap = self.ensure_memory_slider(cx);
        let heap_gib = self.state.config.settings.memory_mb as f32 / 1024.0;
        let disk_busy = self.state.pages.disk.busy;
        let disk_note = if disk_busy {
            t!("gui_screens_settings_007").to_string()
        } else {
            self.state.pages.disk.note.clone()
        };

        let mut swatches = div().h_flex().items_center().gap(px(space::XS));
        for preset in theme::accent_hexes() {
            let selected = accent_value.eq_ignore_ascii_case(preset);
            let focused = focus::register_row_with_window(cx, move |this, window, cx| {
                this.apply_accent(preset, Some(window), cx);
            });
            swatches = swatches.child(
                div()
                    .id(format!("accent-{preset}"))
                    .size(px(26.0))
                    .p(px(2.0))
                    .rounded(px(radius::PILL))
                    .border(px(if focused { 2.0 } else { stroke::THIN }))
                    .border_color(rgb(if focused {
                        colors.border_focus
                    } else if selected {
                        colors.text_primary
                    } else {
                        colors.border_default
                    }))
                    .cursor_pointer()
                    .hover(move |style| style.border_color(rgb(colors.border_strong)))
                    .child(
                        div()
                            .size_full()
                            .rounded(px(radius::PILL))
                            .bg(rgb(theme::accent_rgb(preset).unwrap())),
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.apply_accent(preset, Some(window), cx);
                    })),
            );
        }

        let languages = segmented(
            colors,
            "language",
            &[
                (Language::ZhCn, Language::ZhCn.label()),
                (Language::EnUs, Language::EnUs.label()),
            ],
            self.state.config.settings.language,
            cx,
            |this, cx, language| {
                this.state.config.settings.language = language;
                rust_i18n::set_locale(language.code());
                this.refresh(cx);
            },
        );

        // Four sidebar presentations, same control as the download filter.
        let sidebar_modes = segmented(
            colors,
            "sidebar-mode",
            &[
                (SidebarMode::Full, SidebarMode::Full.label()),
                (SidebarMode::Compact, SidebarMode::Compact.label()),
                (SidebarMode::Hover, SidebarMode::Hover.label()),
                (SidebarMode::Overlay, SidebarMode::Overlay.label()),
            ],
            self.state.config.settings.sidebar_mode,
            cx,
            |this, cx, mode| {
                this.state.config.settings.sidebar_mode = mode;
                this.refresh(cx);
            },
        );

        let appearance = div()
            .v_flex()
            .gap(px(space::MD))
            .p(px(space::LG))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(space::MD))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .gap(px(space::XXS))
                            .child(
                                div()
                                    .text_size(px(font::BODY))
                                    .text_color(rgb(colors.text_primary))
                                    .child(t!("gui_screens_settings_008").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(font::CAPTION))
                                    .text_color(rgb(colors.text_secondary))
                                    .child(
                                        t!("gui_screens_settings_009", current = current)
                                            .to_string(),
                                    ),
                            ),
                    )
                    .child(button(toggle_label, cx, move |this, cx| {
                        theme::set(next, &this.state.config.settings.accent, cx);
                        this.state.config.settings.theme = next;
                        this.refresh(cx);
                    })),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .v_flex()
                            .gap(px(space::XXS))
                            .child(
                                div()
                                    .text_size(px(font::BODY))
                                    .text_color(rgb(colors.text_primary))
                                    .child(t!("gui_screens_settings_031").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(font::CAPTION))
                                    .text_color(rgb(colors.text_secondary))
                                    .child(t!("gui_screens_settings_032").to_string()),
                            ),
                    )
                    .child(languages),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(space::SM))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap(px(space::MD))
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .gap(px(space::XXS))
                                    .child(
                                        div()
                                            .text_size(px(font::BODY))
                                            .text_color(rgb(colors.text_primary))
                                            .child(t!("gui_screens_settings_010").to_string()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(font::CAPTION))
                                            .text_color(rgb(colors.text_secondary))
                                            .child(
                                                t!(
                                                    "gui_screens_settings_011",
                                                    accent_value = accent_value
                                                )
                                                .to_string(),
                                            ),
                                    ),
                            )
                            .child(swatches)
                            .child(
                                div().w(px(132.0)).flex_shrink_0().child(
                                    Input::new(&accent_input)
                                        .appearance(true)
                                        .text_size(px(font::BODY)),
                                ),
                            )
                            .child(button(
                                &t!("gui_screens_settings_012"),
                                cx,
                                move |this, cx| {
                                    let value = this
                                        .views
                                        .settings
                                        .accent
                                        .get()
                                        .map(|input| input.read(cx).value().to_string())
                                        .unwrap_or_default();
                                    this.apply_accent(&value, None, cx);
                                },
                            )),
                    )
                    .children(accent_note.map(|note| {
                        div()
                            .text_size(px(font::CAPTION))
                            .text_color(rgb(colors.status_danger))
                            .child(note)
                    })),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(space::SM))
                    // The caption sits above the picker: three labels do not fit
                    // beside it at the minimum window width.
                    .child(
                        div()
                            .v_flex()
                            .gap(px(space::XXS))
                            .child(
                                div()
                                    .text_size(px(font::BODY))
                                    .text_color(rgb(colors.text_primary))
                                    .child(t!("gui_screens_settings_013").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(font::CAPTION))
                                    .text_color(rgb(colors.text_secondary))
                                    .child(t!("gui_screens_settings_014").to_string()),
                            ),
                    )
                    .child(sidebar_modes),
            )
            .child(
                div()
                    .v_flex()
                    .gap(px(space::XXS))
                    .child(checkbox(
                        &t!("gui_screens_settings_015"),
                        self.state.config.settings.show_player_model,
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.config.settings.show_player_model =
                                !this.state.config.settings.show_player_model;
                            this.refresh(cx);
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(font::CAPTION))
                            .text_color(rgb(colors.text_secondary))
                            .child(t!("gui_screens_settings_016").to_string()),
                    ),
            );

        let heap_slider = heap.clone();
        let heap_focused = focus::register_slider(
            cx,
            std::rc::Rc::new(move |delta, _this, window, cx| {
                heap_slider.update(cx, |state, cx| {
                    let step = state.step_value();
                    state.step_thumb(false, delta as f32 * step, window, cx);
                });
            }),
        );
        let memory = div()
            .v_flex()
            .gap(px(space::SM))
            .p(px(space::LG))
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_settings_017").to_string()),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(space::MD))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w(px(layout::SLIDER_MIN))
                            .children(slider_focus_frame(colors, heap_focused))
                            .child(Slider::new(&heap).horizontal().bg(rgb(colors.fill_primary))),
                    )
                    .child(
                        div()
                            .w(px(72.0))
                            .flex_shrink_0()
                            .text_size(px(font::BODY))
                            .text_color(rgb(colors.text_primary))
                            .child(format!("{heap_gib:.1} GB")),
                    ),
            );

        let download = div()
            .v_flex()
            .gap(px(space::SM))
            .p(px(space::LG))
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_settings_018").to_string()),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(space::MD))
                    .child(
                        div().flex_1().child(
                            Input::new(&proxy)
                                .appearance(true)
                                .text_size(px(font::BODY)),
                        ),
                    )
                    .child(button(&t!("gui_screens_settings_019"), cx, |this, cx| {
                        let value = this
                            .views
                            .settings
                            .github_proxy
                            .get()
                            .map(|input| input.read(cx).value().to_string())
                            .unwrap_or_default();
                        let value = value.trim().to_string();
                        this.state.config.settings.github_proxy = value.clone();
                        this.state.feed.status = if value.is_empty() {
                            t!("gui_screens_settings_020").to_string()
                        } else {
                            t!("gui_screens_settings_021", value = value).to_string()
                        };
                        this.state.log(this.state.feed.status.clone());
                        this.refresh(cx);
                    })),
            );

        let disk = div()
            .v_flex()
            .gap(px(space::SM))
            .p(px(space::LG))
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_settings_022").to_string()),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(space::MD))
                    .child(button_when(
                        &t!("gui_screens_settings_023"),
                        !disk_busy,
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.clean_language_files();
                            this.refresh(cx);
                        },
                    ))
                    .child(button_when(
                        &t!("gui_screens_settings_024"),
                        !disk_busy,
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.clear_logs();
                            this.refresh(cx);
                        },
                    ))
                    .child(button_when(
                        &t!("gui_screens_settings_025"),
                        !disk_busy,
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.clear_download_cache();
                            this.refresh(cx);
                        },
                    )),
            )
            .child(
                div()
                    .min_h(px(18.0))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(if disk_busy {
                        colors.text_secondary
                    } else {
                        colors.text_primary
                    }))
                    .child(disk_note),
            );

        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut page = div()
            .v_flex()
            .id("settings")
            .flex_1()
            .min_h(px(0.0))
            // The panels do not fit the minimum window height, and the smallest
            // one still has to be reachable.
            .overflow_y_scroll()
            .gap(px(space::MD))
            .child(screen_title(colors, &t!("gui_screens_settings_026")))
            .child(panel_fit_icon(
                colors,
                Some(crate::icons::Icon::Swatch),
                &t!("gui_screens_settings_027"),
                appearance,
            ))
            .child(panel_fit_icon(
                colors,
                Some(crate::icons::Icon::Memory),
                &t!("gui_screens_settings_028"),
                memory,
            ))
            .child(panel_fit_icon(
                colors,
                Some(crate::icons::Icon::Download),
                &t!("gui_screens_settings_029"),
                download,
            ))
            .child(panel_fit_icon(
                colors,
                Some(crate::icons::Icon::Trash),
                &t!("gui_screens_settings_030"),
                disk,
            ));
        #[cfg(target_os = "linux")]
        {
            let sandbox = div()
                .v_flex()
                .gap(px(space::XXS))
                .p(px(space::LG))
                .child(checkbox(
                    &t!("gui_screens_settings_035"),
                    self.state.config.settings.disable_sandbox,
                    cx,
                    |this: &mut Launcher, cx| {
                        if this.state.config.settings.disable_sandbox {
                            this.state.config.settings.disable_sandbox = false;
                            this.state.config.launch_options.disable_sandbox = false;
                        } else {
                            // Turning the sandbox off is dangerous: ask for an
                            // explicit confirmation before changing the setting.
                            this.chrome.sandbox_warning = true;
                        }
                        this.refresh(cx);
                    },
                ))
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_secondary))
                        .child(t!("gui_screens_settings_034").to_string()),
                )
                // The filter only exists on the sandbox launch path: with the
                // sandbox off, the game is spawned directly and never sees a
                // proxy, so the switch has nothing left to control.
                .child(if self.state.config.settings.disable_sandbox {
                    checkbox_disabled(
                        &t!("gui_screens_settings_040"),
                        self.state.config.settings.disable_xfilter,
                        cx,
                    )
                    .into_any_element()
                } else {
                    checkbox(
                        &t!("gui_screens_settings_040"),
                        self.state.config.settings.disable_xfilter,
                        cx,
                        |this: &mut Launcher, cx| {
                            if this.state.config.settings.disable_xfilter {
                                this.state.config.settings.disable_xfilter = false;
                                this.state.config.launch_options.disable_xfilter = false;
                            } else {
                                // Opting out gives the game direct host X11 access:
                                // ask for an explicit confirmation first.
                                this.chrome.xfilter_warning = true;
                            }
                            this.refresh(cx);
                        },
                    )
                    .into_any_element()
                })
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_secondary))
                        .opacity(if self.state.config.settings.disable_sandbox {
                            0.5
                        } else {
                            1.0
                        })
                        .child(t!("gui_screens_settings_041").to_string()),
                );
            page = page.child(panel_fit_icon(
                colors,
                Some(crate::icons::Icon::Shield),
                &t!("gui_screens_settings_033"),
                sandbox,
            ));
        }
        page
    }

    /// The explicit warning shown before the Linux sandbox can be disabled.
    #[cfg(target_os = "linux")]
    pub(crate) fn sandbox_warning_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.chrome.sandbox_warning {
            return None;
        }
        let colors = theme::colors(cx);
        focus::reset(cx);
        let body = div()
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
                    .child(t!("gui_screens_settings_036").to_string()),
            )
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.status_warning))
                    .child(t!("gui_screens_settings_037").to_string()),
            )
            .child(
                div()
                    .h_flex()
                    .gap(px(space::MD))
                    .child(danger_button(
                        &t!("gui_screens_settings_038"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.config.settings.disable_sandbox = true;
                            this.state.config.launch_options.disable_sandbox = true;
                            this.chrome.sandbox_warning = false;
                            this.refresh(cx);
                        },
                    ))
                    .child(button(
                        &t!("gui_screens_settings_039"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.chrome.sandbox_warning = false;
                            this.refresh(cx);
                        },
                    )),
            );
        Some(
            deferred(
                div()
                    .id("sandbox-warning-scrim")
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

    /// The explicit warning shown before the X11 filter is disabled.
    #[cfg(target_os = "linux")]
    pub(crate) fn xfilter_warning_overlay(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.chrome.xfilter_warning {
            return None;
        }
        let colors = theme::colors(cx);
        focus::reset(cx);
        let body = div()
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
                    .child(t!("gui_screens_settings_042").to_string()),
            )
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.status_warning))
                    .child(t!("gui_screens_settings_043").to_string()),
            )
            .child(
                div()
                    .h_flex()
                    .gap(px(space::MD))
                    .child(danger_button(
                        &t!("gui_screens_settings_044"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.state.config.settings.disable_xfilter = true;
                            this.state.config.launch_options.disable_xfilter = true;
                            this.chrome.xfilter_warning = false;
                            this.refresh(cx);
                        },
                    ))
                    .child(button(
                        &t!("gui_screens_settings_039"),
                        cx,
                        |this: &mut Launcher, cx| {
                            this.chrome.xfilter_warning = false;
                            this.refresh(cx);
                        },
                    )),
            );
        Some(
            deferred(
                div()
                    .id("xfilter-warning-scrim")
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
