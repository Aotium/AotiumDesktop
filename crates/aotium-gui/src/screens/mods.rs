//! The Modrinth page: search a Fabric instance's game version, pick a version,
//! install it (plus required Fabric dependencies), and remove what we installed.

use crate::widgets::*;
use crate::*;

impl Launcher {
    pub(crate) fn mods_screen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.state.mods.tab == ModrinthTab::Modpacks {
            return self.modpacks_tab(window, cx).into_any_element();
        }
        let colors = theme::colors(cx);
        let search = self.ensure_mods_search(window, cx);
        let mods = self.state.mods.clone();
        self.ensure_mod_icons(&mods.hits, cx);
        let status = self.state.status.clone();

        if !mods.has_fabric_target() {
            let reason = mods
                .error
                .clone()
                .unwrap_or_else(|| "没有可用的实例".to_string());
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
                        .child("先在主页装一个实例。"),
                )
                .child(div().h_flex().child(button("返回主页", cx, |this, cx| {
                    this.state.show_main();
                    this.refresh(cx);
                })));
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
                .child(div().w(px(520.0)).child(panel_fit(colors, "不可用", body)))
                .child(div().flex_1())
                .child(footer_bar(colors, &status))
                .into_any_element();
        }

        let query = if mods.query.trim().is_empty() {
            "热门模组"
        } else {
            "搜索结果"
        };
        let toolbar = div()
            .v_flex()
            .gap(px(space::SM))
            .mb(px(space::MD))
            .child(self.instance_picker(colors, &mods, cx))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap(px(space::MD))
                    .child(
                        div().flex_1().min_w(px(0.0)).child(
                            Input::new(&search)
                                .appearance(true)
                                .text_size(px(font::BODY)),
                        ),
                    )
                    .child(primary_button("搜索", cx, |this, cx| {
                        this.state.search_mods();
                        this.refresh(cx);
                    })),
            );

        let mut results = div()
            .id("mods-results")
            .v_flex()
            .size_full()
            .min_h(px(0.0))
            .p(px(space::XS))
            .track_scroll(&self.mods_scroll)
            .overflow_y_scroll();
        if mods.searching {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("正在搜索…"),
            );
        } else if mods.hits.is_empty() {
            results = results.child(
                div()
                    .p(px(space::MD))
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("没有找到模组"),
            );
        }
        for (index, hit) in mods.hits.iter().enumerate() {
            let picked = index == mods.selected;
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
                self.mods_scroll.clone(),
                index,
            );
            // Modrinth icons are PNG/JPEG URLs. GPUI's image element fetches the
            // URI through the application's HTTP client and caches the decoded
            // frame, so no launcher-side download is needed. The letter box is
            // both the loading state and the fallback for a missing/broken icon.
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
                .unwrap_or_else(|| mod_icon_letter(colors, &initial));
            results = results.child(
                div()
                    .id(format!("mod-hit-{index}"))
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
                            this.state.select_mods_hit(index);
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
                                    .id(format!("mod-description-{index}"))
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
                    Scrollbar::vertical(&self.mods_scroll)
                        .mode(ScrollbarMode::Always)
                        .viewport_from_layout(),
                ),
            );

        let left = panel(
            colors,
            &format!("{} ({})", query, mods.hits.len()),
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
                "所选模组",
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
                    .child(format!("Minecraft {}，Fabric", mods.game_version)),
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
                        "活动",
                        &self.state.log,
                        &mut self.mods_log,
                    )))
                    .child(div().w(px(layout::DETAILS)).h_full().child(panel(
                        colors,
                        &format!("已安装 ({})", mods.installed.len()),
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
            .unwrap_or_else(|| "无可用实例".to_string());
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
                    this.mods_instance_menu = !this.mods_instance_menu;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_secondary))
                        .child("安装到"),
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
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_secondary))
                        .child("▾"),
                ),
        );
        if self.mods_instance_menu {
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
                        .child("先在主页装个实例"),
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
                                this.mods_instance_menu = false;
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
            .track_scroll(&self.mods_detail_scroll)
            .overflow_y_scroll();

        let Some(hit) = mods.selected_hit() else {
            return div()
                .p(px(space::LG))
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child("从左侧选择一个模组")
                .into_any_element();
        };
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
                    .child(format!(
                        "{}，{} 下载，{}",
                        hit.author,
                        hit.downloads,
                        if hit.environment.is_empty() {
                            "环境未标注".to_string()
                        } else {
                            hit.environment.join(" / ")
                        }
                    )),
            );

        if mods.loading_versions {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("正在读取适用版本…"),
            );
        } else if mods.versions.is_empty() {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(if mods.versions_for.is_some() {
                        "没有适用的版本"
                    } else {
                        "选左侧结果读版本"
                    }),
            );
        } else {
            for (index, version) in mods.versions.iter().enumerate() {
                let picked = index == mods.version_pick;
                let number = version.version_number.clone();
                let kind = release_label(&version.version_type).to_string();
                let size = discover::human_size(version.file_size());
                let focused = focus::register_scrolled_row(
                    cx,
                    move |this, cx| {
                        this.state.select_mod_version(index);
                        this.refresh(cx);
                    },
                    self.mods_detail_scroll.clone(),
                    // The title, description and metadata come before the rows.
                    3 + index,
                );
                body = body.child(
                    div()
                        .id(format!("mod-version-{index}"))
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
                                this.state.select_mod_version(index);
                                this.refresh(cx);
                            }),
                        )
                        .child(
                            div()
                                .id(format!("mod-version-number-{index}"))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .tooltip(full_text_tooltip(number.clone()))
                                .text_size(px(font::BODY))
                                .text_color(rgb(if picked {
                                    colors.text_accent
                                } else {
                                    colors.text_primary
                                }))
                                .child(number),
                        )
                        .child(
                            div()
                                .text_size(px(font::CAPTION))
                                .text_color(rgb(colors.text_secondary))
                                .child(format!("{kind}，{size}")),
                        ),
                );
            }
        }

        let can_install = mods.selected_version().is_some() && !mods.installing;
        let button_label = if mods.installing {
            "安装中…"
        } else {
            "安装"
        };
        let scroll = div().relative().flex_1().min_h(px(0.0)).child(body).child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&self.mods_detail_scroll)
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
            .children(mods.error.clone().map(|error| {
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
            .track_scroll(&self.mods_installed_scroll)
            .overflow_y_scroll();
        if mods.installed.is_empty() {
            body = body.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("还没有安装模组"),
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
                self.mods_installed_scroll.clone(),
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
                    .child(button("移除", cx, move |this, cx| {
                        this.state.remove_mod(&filename);
                        this.refresh(cx);
                    })),
            );
        }
        div().relative().size_full().child(body).child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&self.mods_installed_scroll)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        )
    }

    /// Fetch the visible rows' Modrinth icons through the launcher's own HTTP
    /// client and decode them into GPUI images.
    ///
    /// GPUI's default application has no HTTP client (its `img(url)` loader
    /// would fail every remote image), while this launcher already has one with
    /// the project user agent. Fetching here also lets the row keep its letter
    /// tile while the request is in flight instead of showing a blank box.
    pub(super) fn ensure_mod_icons(
        &mut self,
        hits: &[aotium_core::modrinth::SearchHit],
        cx: &mut Context<Self>,
    ) {
        for url in hits.iter().filter_map(|hit| hit.icon_url.clone()) {
            if self.mod_icons.contains_key(&url) || !self.mod_icons_loading.insert(url.clone()) {
                continue;
            }
            let client = self.icon_client.clone();
            let (sender, receiver) = futures::channel::oneshot::channel();
            let thread_url = url.clone();
            std::thread::spawn(move || {
                let _ = sender.send(fetch_mod_icon(&client, &thread_url));
            });
            cx.spawn(async move |this, cx| {
                let image = receiver.await.ok().flatten();
                let _ = this.update(cx, |this, cx| {
                    this.mod_icons_loading.remove(&url);
                    this.mod_icons.insert(url, image);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn ensure_mods_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(state) = &self.mods_search {
            return state.clone();
        }
        let state = cx.new(|cx| InputState::new(window, cx).placeholder("搜索模组，如 sodium"));
        let initial = self.state.mods.query.clone();
        state.update(cx, |state, cx| state.set_value(initial, window, cx));
        self.mods_search_sub = Some(cx.subscribe(
            &state,
            |this: &mut Launcher, state, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let text = state.read(cx).value().to_string();
                        this.state.set_mods_query(&text);
                    }
                    _ => return,
                }
                this.refresh(cx);
            },
        ));
        self.mods_search = Some(state.clone());
        state
    }
}

/// Fetch one icon and decode it into the form GPUI's asset system expects.
///
/// The bytes are deliberately kept in a decoded `Image` rather than handed to
/// `img(url)`: the application runs with GPUI's default (null) HTTP client, so
/// a URI source cannot load anything on its own.
fn fetch_mod_icon(client: &reqwest::blocking::Client, url: &str) -> Option<Arc<Image>> {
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

/// The letter tile used while an icon loads and when it cannot be loaded.
/// The mod/modpack switch, shaped like the download page's type filters.
pub(super) fn modrinth_tabs(
    mods: &aotium_core::app::ModsUi,
    colors: &'static color::Palette,
    cx: &mut Context<Launcher>,
) -> impl IntoElement {
    let mut bar = div().h_flex().items_center().gap(px(space::XS));
    for tab in [ModrinthTab::Mods, ModrinthTab::Modpacks] {
        let picked = mods.tab == tab;
        let label = match tab {
            ModrinthTab::Mods => "模组",
            ModrinthTab::Modpacks => "整合包",
        };
        let focused = focus::register_row(cx, move |this, cx| {
            this.mods_instance_menu = false;
            this.state.set_modrinth_tab(tab);
            this.refresh(cx);
        });
        bar = bar.child(
            div()
                .id(format!("modrinth-tab-{label}"))
                .px(px(space::MD))
                .py(px(space::XS))
                .bg(rgb(if picked {
                    colors.fill_primary
                } else if focused {
                    colors.hover
                } else {
                    colors.canvas
                }))
                .text_color(rgb(if picked {
                    colors.text_on_fill
                } else {
                    colors.text_secondary
                }))
                .text_size(px(font::CAPTION))
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                        this.mods_instance_menu = false;
                        this.state.set_modrinth_tab(tab);
                        this.refresh(cx);
                    }),
                )
                .child(label),
        );
    }
    bar
}

fn mod_icon_letter(colors: &'static color::Palette, initial: &str) -> AnyElement {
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

fn release_label(kind: &str) -> &'static str {
    match kind {
        "release" => "正式版",
        "beta" => "Beta",
        "alpha" => "Alpha",
        _ => "未知",
    }
}
