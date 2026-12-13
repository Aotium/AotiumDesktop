//! Modrinth modpacks: Fabric-only search and install.
//!
//! The pack downloads its own Minecraft and Fabric versions, so this half of the
//! page does not require an instance to be selected. Installation hands over to
//! the normal download progress screen, which owns the aria2 run and its log.

use super::modrinth::{
    avatar, detail_empty, detail_header, hit_row, results_shell, search_row, version_row,
};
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
        let mods = self.state.pages.mods.clone();
        let packs = self.state.pages.modpacks.clone();
        let Launcher { shell, views, .. } = self;
        views
            .mods
            .icons
            .ensure(&shell.blocking_client, &packs.list.hits, cx);
        let status = self.state.feed.status.clone();

        let toolbar = div()
            .h_flex()
            .items_center()
            .gap(px(space::MD))
            .mb(px(space::MD))
            .child(search_row(&search, cx, |this, cx| {
                this.state.search_modpacks();
                this.refresh(cx);
            }));

        let mut results = div()
            .id("modpacks-results")
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .p(px(space::XS))
            .track_scroll(&self.views.modpacks.scroll)
            .overflow_y_scroll();
        if packs.list.searching {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("正在搜索…"),
            );
        } else if packs.list.hits.is_empty() {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("没有找到整合包"),
            );
        }
        if let Some(error) = &packs.list.error {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.status_warning))
                    .child(error.clone()),
            );
        }
        for (index, hit) in packs.list.hits.iter().enumerate() {
            let picked = index == packs.list.selected;
            let title = hit.title.clone();
            let description = hit.description.clone();
            let downloads = hit.downloads;
            let initial = title.chars().next().unwrap_or('?').to_string();
            let icon = hit
                .icon_url
                .as_ref()
                .and_then(|url| self.views.mods.icons.get(url));
            let focused = focus::register_scrolled_row(
                cx,
                move |this, cx| {
                    this.state.select_modpack_hit(index);
                    this.refresh(cx);
                },
                self.views.modpacks.scroll.clone(),
                index,
            );
            results = results.child(hit_row(
                colors,
                "modpack",
                index,
                avatar(icon, colors, &initial),
                title,
                description,
                downloads,
                picked,
                focused,
                cx,
                move |this, cx| {
                    this.state.select_modpack_hit(index);
                    this.refresh(cx);
                },
            ));
        }

        let left = panel(
            colors,
            &format!("整合包 ({})", packs.list.hits.len()),
            div()
                .v_flex()
                .size_full()
                .min_h(px(0.0))
                .p(px(space::MD))
                .child(toolbar)
                .child(results_shell(&self.views.modpacks.scroll, results)),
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
            return detail_empty(colors, "从左侧选择一个整合包").into_any_element();
        };

        let mut body = div()
            .id("modpacks-detail")
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::XS))
            .px(px(space::XS))
            .track_scroll(&self.views.modpacks.detail_scroll)
            .overflow_y_scroll();

        body = body.child(detail_header(
            colors,
            hit.title.clone(),
            hit.description.clone(),
            format!("{}，{} 次下载", hit.author, hit.downloads),
        ));

        if packs.list.loading_versions {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("正在读取适用版本…"),
            );
        } else if packs.list.versions.is_empty() {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(if packs.list.versions_for.is_some() {
                        "没有可安装版本"
                    } else {
                        "选择整合包后读取版本"
                    }),
            );
        }
        for (index, version) in packs.list.versions.iter().enumerate() {
            let picked = index == packs.list.version_pick;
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
                self.views.modpacks.detail_scroll.clone(),
                // Title, description and metadata come before the rows.
                3 + index,
            );
            body = body.child(version_row(
                colors,
                "modpack-version",
                index,
                label,
                date.to_string(),
                font::CAPTION,
                picked,
                focused,
                cx,
                move |this, cx| {
                    this.state.select_modpack_version(index);
                    this.refresh(cx);
                },
            ));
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
        } else if !packs.list.versions.is_empty() {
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
        let initial = self.state.pages.modpacks.list.query.clone();
        let fresh = self.views.modpacks.search.is_new();
        let state = self.views.modpacks.search.get_or_create(
            cx,
            |cx| InputState::new(window, cx).placeholder("搜索整合包"),
            |this: &mut Launcher, state: Entity<InputState>, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.state.set_modpacks_query(&text);
                    }
                    _ => return,
                }
                this.refresh(cx);
            },
        );
        if fresh {
            state.update(cx, |state, cx| state.set_value(initial, window, cx));
        }
        state
    }
}
