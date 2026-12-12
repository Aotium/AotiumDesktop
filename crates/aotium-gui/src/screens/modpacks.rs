//! Modrinth modpacks: Fabric-only search and install.
//!
//! The pack downloads its own Minecraft and Fabric versions, so this half of the
//! page does not require an instance to be selected. Installation hands over to
//! the normal download progress screen, which owns the aria2 run and its log.

use crate::widgets::*;
use crate::*;

impl Launcher {
    /// The modpack half of the Modrinth page. The page's mod/modpack switch is
    /// in `screens::mods`, next to the title shared by both halves.
    pub(crate) fn modpacks_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = theme::colors(cx);
        let search = self.ensure_modpacks_search(window, cx);
        let mods = self.state.mods.clone();
        let packs = self.state.modpacks.clone();
        self.ensure_mod_icons(&packs.hits, cx);
        let status = self.state.status.clone();

        let toolbar = div()
            .h_flex()
            .items_center()
            .gap(px(space::MD))
            .mb(px(space::MD))
            .child(
                div().flex_1().min_w(px(0.0)).child(
                    Input::new(&search)
                        .appearance(true)
                        .text_size(px(font::BODY)),
                ),
            )
            .child(primary_button("搜索", cx, |this, cx| {
                this.state.search_modpacks();
                this.refresh(cx);
            }));

        let mut results = div()
            .id("modpacks-results")
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .p(px(space::XS))
            .track_scroll(&self.modpacks_scroll)
            .overflow_y_scroll();
        if packs.searching {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("正在搜索…"),
            );
        } else if packs.hits.is_empty() {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("没有找到整合包"),
            );
        }
        if let Some(error) = &packs.error {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.status_warning))
                    .child(error.clone()),
            );
        }
        for (index, hit) in packs.hits.iter().enumerate() {
            let picked = index == packs.selected;
            let title = hit.title.clone();
            let description = hit.description.clone();
            let downloads = hit.downloads;
            let initial = title.chars().next().unwrap_or('?').to_string();
            let icon = hit
                .icon_url
                .as_ref()
                .and_then(|url| self.mod_icons.get(url))
                .and_then(|icon| icon.clone())
                .map(|image| {
                    img(image)
                        .w(px(40.0))
                        .h(px(40.0))
                        .object_fit(ObjectFit::Cover)
                        .rounded(px(radius::SM))
                        .into_any_element()
                })
                .unwrap_or_else(|| pack_icon(colors, &initial));
            let focused = focus::register_scrolled_row(
                cx,
                move |this, cx| {
                    this.state.select_modpack_hit(index);
                    this.refresh(cx);
                },
                self.modpacks_scroll.clone(),
                index,
            );
            results = results.child(
                div()
                    .id(format!("modpack-hit-{index}"))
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
                    .bg(rgb(if picked {
                        colors.selected
                    } else if focused {
                        colors.hover
                    } else {
                        colors.canvas
                    }))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(colors.hover)))
                    .on_click(
                        cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                            this.state.select_modpack_hit(index);
                            this.refresh(cx);
                        }),
                    )
                    .child(div().w(px(40.0)).h(px(40.0)).flex_shrink_0().child(icon))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(space::XXS))
                            .child(
                                div()
                                    .text_size(px(font::BODY))
                                    .text_color(rgb(if picked {
                                        colors.text_accent
                                    } else {
                                        colors.text_primary
                                    }))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id(format!("modpack-description-{index}"))
                                    .truncate()
                                    .tooltip(full_text_tooltip(description.clone()))
                                    .text_size(px(font::CAPTION))
                                    .text_color(rgb(colors.text_secondary))
                                    .child(description),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(font::CAPTION))
                            .text_color(rgb(colors.text_secondary))
                            .child(format!("{} 次下载", downloads)),
                    ),
            );
        }

        let results_shell = div()
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .child(results)
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&self.modpacks_scroll)
                        .mode(ScrollbarMode::Always)
                        .viewport_from_layout(),
                ),
            );

        let left = panel(
            colors,
            &format!("整合包 ({})", packs.hits.len()),
            div()
                .v_flex()
                .size_full()
                .min_h(px(0.0))
                .p(px(space::MD))
                .child(toolbar)
                .child(results_shell),
            true,
        );

        let right = div()
            .v_flex()
            .w(px(layout::DETAILS))
            .h_full()
            .min_h(px(0.0))
            .child(panel(
                colors,
                "所选整合包",
                self.modpacks_detail(colors, &packs, cx),
                true,
            ));

        div()
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::MD))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(space::MD))
                    .child(screen_title(colors, "Modrinth"))
                    .child(super::mods::modrinth_tabs(&mods, colors, cx)),
            )
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("只支持 Fabric 整合包。"),
            )
            .child(
                div()
                    .h_flex()
                    .flex_1()
                    .h_full()
                    .items_stretch()
                    .min_h(px(0.0))
                    .gap(px(space::MD))
                    .child(left)
                    .child(right),
            )
            .child(footer_bar(colors, &status))
            .into_any_element()
    }

    fn modpacks_detail(
        &mut self,
        colors: &'static color::Palette,
        packs: &aotium_core::app::ModpacksUi,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(hit) = packs.selected_hit() else {
            return div()
                .p(px(space::LG))
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child("从左侧选择一个整合包")
                .into_any_element();
        };

        let mut body = div()
            .id("modpacks-detail")
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::XS))
            .px(px(space::XS))
            .track_scroll(&self.modpacks_detail_scroll)
            .overflow_y_scroll();

        body = body
            .child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child(hit.title.clone()),
            )
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(hit.description.clone()),
            )
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(format!("{}，{} 次下载", hit.author, hit.downloads)),
            );

        if packs.loading_versions {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("正在读取适用版本…"),
            );
        } else if packs.versions.is_empty() {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(if packs.versions_for.is_some() {
                        "没有可安装版本"
                    } else {
                        "选择整合包后读取版本"
                    }),
            );
        }
        for (index, version) in packs.versions.iter().enumerate() {
            let picked = index == packs.version_pick;
            let label = format!("{}，{}", version.version_number, version.version_type);
            let date = version
                .date_published
                .get(..10)
                .unwrap_or(&version.date_published);
            let focused = focus::register_scrolled_row(
                cx,
                move |this, cx| {
                    this.state.select_modpack_version(index);
                    this.refresh(cx);
                },
                self.modpacks_detail_scroll.clone(),
                // Title, description and metadata come before the rows.
                3 + index,
            );
            body = body.child(
                div()
                    .id(format!("modpack-version-{index}"))
                    .h_flex()
                    .items_center()
                    .gap(px(space::SM))
                    .px(px(space::SM))
                    .py(px(space::XS))
                    .cursor_pointer()
                    .border(px(stroke::THIN))
                    .border_color(rgb(if focused {
                        colors.border_focus
                    } else {
                        colors.border_default
                    }))
                    .bg(rgb(if picked {
                        colors.selected
                    } else {
                        colors.canvas
                    }))
                    .hover(move |style| style.bg(rgb(colors.hover)))
                    .on_click(
                        cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                            this.state.select_modpack_version(index);
                            this.refresh(cx);
                        }),
                    )
                    .child(
                        div()
                            .id(format!("modpack-version-label-{index}"))
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .tooltip(full_text_tooltip(label.clone()))
                            .text_size(px(font::CAPTION))
                            .text_color(rgb(colors.text_primary))
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(px(font::CAPTION))
                            .text_color(rgb(colors.text_secondary))
                            .child(date.to_string()),
                    ),
            );
        }

        let action = div().w_full().p(px(space::XS)).child(if packs.installing {
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(
                    packs
                        .message
                        .clone()
                        .unwrap_or_else(|| "正在安装…".to_string()),
                )
                .into_any_element()
        } else if !packs.versions.is_empty() {
            primary_button("安装所选整合包", cx, |this, cx| {
                this.state.install_selected_modpack();
                this.refresh(cx);
            })
            .into_any_element()
        } else {
            div().into_any_element()
        });

        div()
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .child(body)
            .child(action)
            .into_any_element()
    }

    fn ensure_modpacks_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(state) = &self.modpacks_search {
            return state.clone();
        }
        let state = cx.new(|cx| InputState::new(window, cx).placeholder("搜索整合包"));
        let initial = self.state.modpacks.query.clone();
        state.update(cx, |state, cx| state.set_value(initial, window, cx));
        self.modpacks_search_sub = Some(cx.subscribe(
            &state,
            |this: &mut Launcher, state, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.state.set_modpacks_query(&text);
                    }
                    _ => return,
                }
                this.refresh(cx);
            },
        ));
        self.modpacks_search = Some(state.clone());
        state
    }
}

fn pack_icon(colors: &'static color::Palette, initial: &str) -> AnyElement {
    div()
        .w(px(40.0))
        .h(px(40.0))
        .border(px(stroke::THIN))
        .border_color(rgb(colors.border_default))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(font::BODY))
        .text_color(rgb(colors.text_accent))
        .child(initial.to_string())
        .into_any_element()
}
