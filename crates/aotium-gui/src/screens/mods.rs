//! The Modrinth page: search a Fabric instance's game version, pick a version,
//! install it (plus required Fabric dependencies), and remove what we installed.

use super::modrinth::{
    avatar, detail_empty, detail_header, hit_row, release_label, results_shell, search_row,
    version_row,
};
use crate::widgets::*;
use crate::*;

impl Launcher {
    pub(crate) fn mods_screen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.state.pages.mods.tab == ModrinthTab::Modpacks {
            return self.modpacks_tab(window, cx).into_any_element();
        }
        let colors = theme::colors(cx);
        let search = self.ensure_mods_search(window, cx);
        let mods = self.state.pages.mods.clone();
        let Launcher { shell, views, .. } = self;
        views
            .mods
            .icons
            .ensure(&shell.blocking_client, &mods.list.hits, cx);
        let status = self.state.feed.status.clone();

        if !mods.has_fabric_target() {
            let reason = mods
                .list
                .error
                .clone()
                .unwrap_or_else(|| t!("gui_screens_mods_001").to_string());
            let body = div()
                .v_flex()
                .gap(px(space::MD))
                .p(px(space::LG))
                .child(
                    div()
                        .text_size(px(font::BODY))
                        .text_color(rgb(colors.status_warning))
                        .child(reason),
                )
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_secondary))
                        .child(t!("gui_screens_mods_002").to_string()),
                )
                .child(div().h_flex().child(button(
                    &t!("gui_screens_mods_003"),
                    cx,
                    |this, cx| {
                        this.state.show_main();
                        this.refresh(cx);
                    },
                )));
            return div()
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
                        .child(modrinth_tabs(&mods, colors, cx)),
                )
                .child(div().w(px(520.0)).child(panel_fit(
                    colors,
                    &t!("gui_screens_mods_004"),
                    body,
                )))
                .child(div().flex_1())
                .child(footer_bar(colors, &status))
                .into_any_element();
        }

        let query = if mods.list.query.trim().is_empty() {
            t!("gui_screens_mods_005").to_string()
        } else {
            t!("gui_screens_mods_006").to_string()
        };
        let toolbar = div()
            .v_flex()
            .gap(px(space::SM))
            .mb(px(space::MD))
            .child(self.instance_picker(colors, &mods, cx))
            .child(search_row(&search, cx, |this, cx| {
                this.state.search_mods();
                this.refresh(cx);
            }));

        let mut results = div()
            .id("mods-results")
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .p(px(space::XS))
            .track_scroll(&self.views.mods.scroll)
            .overflow_y_scroll();
        if mods.list.searching {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_mods_007").to_string()),
            );
        } else if mods.list.hits.is_empty() {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_mods_008").to_string()),
            );
        }
        for (index, hit) in mods.list.hits.iter().enumerate() {
            let picked = index == mods.list.selected;
            let initial = hit.title.chars().next().unwrap_or('?').to_string();
            let title = hit.title.clone();
            let description = hit.description.clone();
            let downloads = hit.downloads;
            let focused = focus::register_scrolled_row(
                cx,
                move |this, cx| {
                    this.state.select_mods_hit(index);
                    this.refresh(cx);
                },
                self.views.mods.scroll.clone(),
                index,
            );
            // Modrinth icons are PNG/JPEG URLs. GPUI's image element fetches the
            // URI through the application's HTTP client and caches the decoded
            // frame, so no launcher-side download is needed. The letter box is
            // both the loading state and the fallback for a missing/broken icon.
            let icon = hit
                .icon_url
                .as_ref()
                .and_then(|url| self.views.mods.icons.get(url));
            results = results.child(hit_row(
                colors,
                "mod",
                index,
                avatar(icon, colors, &initial),
                title,
                description,
                downloads,
                picked,
                focused,
                cx,
                move |this, cx| {
                    this.state.select_mods_hit(index);
                    this.refresh(cx);
                },
            ));
        }

        let left = panel(
            colors,
            format!("{} ({})", query, mods.list.hits.len()),
            div()
                .v_flex()
                .size_full()
                .min_h(px(0.0))
                .p(px(space::MD))
                .child(toolbar)
                .child(results_shell(&self.views.mods.scroll, results)),
            true,
        );

        let right = div()
            .v_flex()
            .w(px(layout::DETAILS))
            .h_full()
            .min_h(px(0.0))
            .child(panel(
                colors,
                &t!("gui_screens_mods_009"),
                self.mods_detail(colors, &mods, cx),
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
                    .child(modrinth_tabs(&mods, colors, cx)),
            )
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_mods_010", arg1 = mods.game_version).to_string()),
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
            .child(
                div()
                    .h_flex()
                    // Fixed: the installed panel next to the log keeps its
                    // height whether or not the log is folded.
                    .h(px(150.0))
                    .gap(px(space::MD))
                    .child(div().flex_1().h_full().child(log_pane(
                        colors,
                        cx,
                        LogPane::Mods,
                        "mods-log",
                        &t!("gui_screens_mods_011"),
                        &self.state.feed.log,
                        &mut self.views.mods.log,
                    )))
                    .child(div().w(px(layout::DETAILS)).h_full().child(panel(
                        colors,
                        &t!("gui_screens_mods_012", arg1 = mods.installed.len()),
                        self.mods_installed(colors, &mods, cx),
                        true,
                    ))),
            )
            .child(footer_bar(colors, &status))
            .into_any_element()
    }

    /// The install destination picker. It is a real dropdown because the mod
    /// page no longer silently follows the version selected on the home page.
    fn instance_picker(
        &self,
        colors: &'static color::Palette,
        mods: &aotium_core::app::ModsUi,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = mods
            .instances
            .get(mods.instance_pick)
            .map(aotium_core::app::FabricInstance::label)
            .unwrap_or_else(|| t!("gui_screens_mods_013").to_string());
        let mut picker = div().relative().flex_shrink_0().w_full().child(
            div()
                .id("mods-instance-picker")
                .w_full()
                .h_flex()
                .h(px(layout::CONTROL_HEIGHT))
                .items_center()
                .gap(px(space::SM))
                .px(px(space::MD))
                .border(px(stroke::THIN))
                .border_color(rgb(colors.border_default))
                .bg(rgb(colors.surface))
                .cursor_pointer()
                .hover(move |style| style.bg(rgb(colors.hover)))
                .on_click(cx.listener(|this: &mut Launcher, _event, _window, cx| {
                    this.views.mods.instance_menu = !this.views.mods.instance_menu;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_secondary))
                        .child(t!("gui_screens_mods_014").to_string()),
                )
                .child(
                    div()
                        .id("mods-instance-current")
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .tooltip(full_text_tooltip(current.clone()))
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_primary))
                        .child(current),
                )
                .child(crate::icons::icon(
                    crate::icons::Icon::ChevronDown,
                    colors.text_secondary,
                )),
        );
        if self.views.mods.instance_menu {
            let mut popup = div()
                .absolute()
                .top(px(40.0))
                .left(px(0.0))
                .w_full()
                .v_flex()
                .bg(rgb(colors.surface))
                .border(px(stroke::THIN))
                .border_color(rgb(colors.border_default))
                .rounded(px(radius::SM))
                .py(px(space::XS));
            if mods.instances.is_empty() {
                popup = popup.child(
                    div()
                        .px(px(space::MD))
                        .py(px(space::SM))
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_secondary))
                        .child(t!("gui_screens_mods_015").to_string()),
                );
            }
            for (index, instance) in mods.instances.iter().enumerate() {
                let picked = index == mods.instance_pick;
                let label = instance.label();
                popup = popup.child(
                    div()
                        .id(format!("mods-instance-{index}"))
                        .h_flex()
                        .h(px(layout::CONTROL_HEIGHT))
                        .items_center()
                        .px(px(space::MD))
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(if picked {
                            colors.text_accent
                        } else {
                            colors.text_primary
                        }))
                        .bg(rgb(if picked {
                            colors.selected
                        } else {
                            colors.surface
                        }))
                        .cursor_pointer()
                        .hover(move |style| style.bg(rgb(colors.hover)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                                this.views.mods.instance_menu = false;
                                this.state.select_mod_instance(index);
                                this.refresh(cx);
                            }),
                        )
                        .child(label),
                );
            }
            picker = picker.child(deferred(popup));
        }
        picker
    }

    fn mods_detail(
        &mut self,
        colors: &'static color::Palette,
        mods: &aotium_core::app::ModsUi,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut body = div()
            .id("mods-detail")
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .gap(px(space::XXS))
            .px(px(space::XS))
            .track_scroll(&self.views.mods.detail_scroll)
            .overflow_y_scroll();

        let Some(hit) = mods.selected_hit() else {
            return detail_empty(colors, &t!("gui_screens_mods_016")).into_any_element();
        };
        body = body.child(detail_header(
            colors,
            hit.title.clone(),
            hit.description.clone(),
            t!(
                "gui_screens_mods_029",
                arg1 = hit.author,
                arg2 = hit.downloads,
                arg3 = if hit.environment.is_empty() {
                    t!("gui_screens_mods_017").to_string()
                } else {
                    hit.environment.join(" / ")
                }
            )
            .to_string(),
        ));

        if mods.list.loading_versions {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_mods_018").to_string()),
            );
        } else if mods.list.versions.is_empty() {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(if mods.list.versions_for.is_some() {
                        t!("gui_screens_mods_019").to_string()
                    } else {
                        t!("gui_screens_mods_020").to_string()
                    }),
            );
        } else {
            for (index, version) in mods.list.versions.iter().enumerate() {
                let picked = index == mods.list.version_pick;
                let number = version.version_number.clone();
                let kind = release_label(&version.version_type).to_string();
                let size = discover::human_size(version.file_size());
                let focused = focus::register_scrolled_row(
                    cx,
                    move |this, cx| {
                        this.state.select_mod_version(index);
                        this.refresh(cx);
                    },
                    self.views.mods.detail_scroll.clone(),
                    // The title, description and metadata come before the rows.
                    3 + index,
                );
                body = body.child(version_row(
                    colors,
                    "mod-version",
                    index,
                    number,
                    t!("gui_screens_mods_021", kind = kind, size = size).to_string(),
                    font::BODY,
                    picked,
                    focused,
                    cx,
                    move |this, cx| {
                        this.state.select_mod_version(index);
                        this.refresh(cx);
                    },
                ));
            }
        }

        let can_install = mods.selected_version().is_some() && !mods.installing;
        let button_label = if mods.installing {
            t!("gui_screens_mods_022").to_string()
        } else {
            t!("gui_screens_mods_023").to_string()
        };
        let scroll = div().relative().flex_1().min_h(px(0.0)).child(body).child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&self.views.mods.detail_scroll)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        );

        div()
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .child(scroll)
            .children(mods.message.clone().map(|message| {
                div()
                    .px(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(message)
            }))
            .children(mods.list.error.clone().map(|error| {
                div()
                    .px(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.status_danger))
                    .child(error)
            }))
            .child(div().p(px(space::MD)).child(primary_button_when(
                button_label,
                can_install,
                cx,
                |this, cx| {
                    this.state.install_selected_mod();
                    this.refresh(cx);
                },
            )))
            .into_any_element()
    }

    fn mods_installed(
        &mut self,
        colors: &'static color::Palette,
        mods: &aotium_core::app::ModsUi,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut body = div()
            .id("mods-installed")
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .gap(px(space::XXS))
            .p(px(space::XS))
            .track_scroll(&self.views.mods.installed_scroll)
            .overflow_y_scroll();
        if mods.installed.is_empty() {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(t!("gui_screens_mods_024").to_string()),
            );
        }
        for (index, entry) in mods.installed.iter().rev().enumerate() {
            let filename = entry.filename.clone();
            let focused = focus::register_scrolled_row(
                cx,
                {
                    let filename = filename.clone();
                    move |this, cx| {
                        this.state.remove_mod(&filename);
                        this.refresh(cx);
                    }
                },
                self.views.mods.installed_scroll.clone(),
                index,
            );
            body = body.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(space::SM))
                    .border_b(px(stroke::THIN))
                    .border_color(rgb(if focused {
                        colors.border_focus
                    } else {
                        colors.border_default
                    }))
                    .bg(rgb(if focused { colors.hover } else { colors.canvas }))
                    .px(px(space::SM))
                    .py(px(space::SM))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .id(format!("installed-mod-title-{index}"))
                                    .truncate()
                                    .tooltip(full_text_tooltip(format!(
                                        "{} {}",
                                        entry.title, entry.version_number
                                    )))
                                    .text_size(px(font::CAPTION))
                                    .text_color(rgb(colors.text_primary))
                                    .child(format!("{} {}", entry.title, entry.version_number)),
                            )
                            .child(
                                div()
                                    .id(format!("installed-mod-file-{index}"))
                                    .truncate()
                                    .tooltip(full_text_tooltip(entry.filename.clone()))
                                    .text_size(px(font::CAPTION))
                                    .text_color(rgb(colors.text_secondary))
                                    .child(entry.filename.clone()),
                            ),
                    )
                    .child(button(&t!("gui_screens_mods_025"), cx, move |this, cx| {
                        this.state.remove_mod(&filename);
                        this.refresh(cx);
                    })),
            );
        }
        div().relative().size_full().child(body).child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&self.views.mods.installed_scroll)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        )
    }

    fn ensure_mods_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let initial = self.state.pages.mods.list.query.clone();
        let fresh = self.views.mods.search.is_new();
        let state = self.views.mods.search.get_or_create(
            cx,
            |cx| InputState::new(window, cx).placeholder(t!("gui_screens_mods_026").to_string()),
            |this: &mut Launcher, state: Entity<InputState>, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.state.set_mods_query(&text);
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

/// Fetch one icon and decode it into the form GPUI's asset system expects.
///
/// The bytes are deliberately kept in a decoded `Image` rather than handed to
/// `img(url)`: the application runs with GPUI's default (null) HTTP client, so
/// a URI source cannot load anything on its own.
pub(crate) fn fetch_mod_icon(client: &reqwest::blocking::Client, url: &str) -> Option<Arc<Image>> {
    let response = client.get(url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = response.bytes().ok()?.to_vec();
    let format = image_format(&bytes)?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

fn image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        == Some(b'<')
    {
        Some(ImageFormat::Svg)
    } else {
        None
    }
}

/// The mod/modpack switch, shaped like the download page's type filters.
pub(super) fn modrinth_tabs(
    mods: &aotium_core::app::ModsUi,
    colors: &'static color::Palette,
    cx: &mut Context<Launcher>,
) -> impl IntoElement {
    segmented(
        colors,
        "modrinth-tab",
        &[
            (ModrinthTab::Mods, t!("gui_screens_mods_027").to_string()),
            (
                ModrinthTab::Modpacks,
                t!("gui_screens_mods_028").to_string(),
            ),
        ],
        mods.tab,
        cx,
        |this, cx, tab| {
            this.views.mods.instance_menu = false;
            this.state.set_modrinth_tab(tab);
            this.refresh(cx);
        },
    )
}
