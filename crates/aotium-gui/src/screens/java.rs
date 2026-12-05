//! The dependency page: the Java 28 EA JDK, aria2c and TinyRemapper under
//! 必需品, and Arthas under 可选的. Each is a compact card instead of a
//! page-filling list — one pinned build, one button — because the launcher
//! offers exactly one of each. The first three are required before a version
//! can be installed, and the download page says which one is missing.
//!
//! Arthas checks its own `release.json` and can be installed or updated in
//! place; the debug menu attaches whatever build is on disk.

use crate::widgets::*;
use crate::*;

impl Launcher {
    pub(crate) fn java_screen(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = theme::colors(cx);
        let show_loading = self.loading_visible(crate::LoadingKey::Java);

        let java = &self.state.java;
        let runtime = java.selected_runtime().cloned();
        let installed = java.is_installed(crate::java::FEATURE);
        let update = java.update_count() > 0;
        let busy = java.stage == JavaStage::Downloading;
        let progress = java.progress_text();
        let fraction = if java.progress.1 > 0 {
            java.progress.0 as f32 / java.progress.1 as f32
        } else {
            0.0
        };
        let message = java.message.clone();
        let stage = java.stage;

        // One button, three states: nothing installed → download; installed and
        // current → a greyed-out update; installed and behind → an update.
        let (label, can_click) = match (runtime.is_some(), installed, update) {
            (false, _, _) => ("下载", false),
            (true, false, _) => ("下载", true),
            (true, true, true) => ("更新", true),
            (true, true, false) => ("更新", false),
        };
        let can_click = can_click && !busy;
        let update_action = installed;

        let mut card = div().v_flex().gap(px(space::SM)).p(px(space::LG));
        let summary = div()
            .h_flex()
            .items_center()
            .gap(px(space::MD))
            .child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child(format!("Java {} EA JDK", crate::java::FEATURE)),
            )
            .children(installed.then(|| chip(colors, "已装", colors.status_success)))
            .children((installed && update).then(|| chip(colors, "可更新", colors.status_warning)));
        card = card.child(summary);
        if let Some(runtime) = &runtime {
            card = card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(format!(
                        "{} · {}",
                        runtime.version(),
                        discover::human_size(runtime.size)
                    )),
            );
        }

        if runtime.is_none() {
            let empty = if show_loading || stage == JavaStage::Loading {
                "正在查询 Adoptium…"
            } else {
                "Adoptium 没有返回可下载的 Java"
            };
            card = card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(empty),
            );
        }

        if !progress.is_empty() {
            card = card
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_primary))
                        .child(progress),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(layout::PROGRESS_HEIGHT))
                        .rounded(px(radius::SM))
                        .bg(rgb(colors.raised))
                        .child(
                            div()
                                .h_full()
                                .rounded(px(radius::SM))
                                .bg(rgb(colors.fill_primary))
                                .w(relative(fraction.max(0.001))),
                        ),
                );
        }
        if let Some(message) = message {
            card = card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(message),
            );
        }

        // The button lives with the thing it acts on, not in the page footer:
        // the footer stays for the status line, and the next dependency will
        // bring its own button.
        card = card.child(div().flex_1());
        card = card.child(
            div()
                .h_flex()
                .w_full()
                .items_center()
                .gap(px(space::MD))
                .child(div().flex_1())
                .children(busy.then(|| chip(colors, "下载中", colors.status_warning)))
                .child(primary_button_when(
                    label,
                    can_click,
                    cx,
                    move |this, cx| {
                        if update_action {
                            this.state.start_java_updates();
                        } else {
                            this.state.start_java_download();
                        }
                        this.refresh(cx);
                    },
                )),
        );

        // One card per dependency; each carries the button that acts on it.
        let aria2 = &self.state.aria2;
        let aria2_installed = aria2.installed.clone();
        let aria2_build = aria2.build;
        let aria2_busy = aria2.downloading;
        let aria2_update = aria2.update_available();
        let aria2_progress = aria2.progress_text();
        let aria2_fraction = if aria2.progress.1 > 0 {
            aria2.progress.0 as f32 / aria2.progress.1 as f32
        } else {
            0.0
        };
        let aria2_message = aria2.message.clone();

        // Same shape as the Java card: download until installed, then a greyed
        // out update that lights up when the pinned build is newer.
        let (aria2_label, aria2_can_click) = match (
            aria2_build.is_some(),
            aria2_installed.is_some(),
            aria2_update,
        ) {
            (false, _, _) => ("下载", false),
            (true, false, _) => ("下载", true),
            (true, true, true) => ("更新", true),
            (true, true, false) => ("更新", false),
        };
        let aria2_can_click = aria2_can_click && !aria2_busy;

        let mut aria2_card = div().v_flex().gap(px(space::SM)).p(px(space::LG));
        let mut aria2_summary = div()
            .h_flex()
            .items_center()
            .gap(px(space::MD))
            .child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child("aria2c"),
            )
            .children(
                aria2_installed
                    .is_some()
                    .then(|| chip(colors, "已装", colors.status_success)),
            )
            .children(
                (aria2_installed.is_some() && aria2_update)
                    .then(|| chip(colors, "可更新", colors.status_warning)),
            );
        if let Some(version) = &aria2_installed {
            aria2_summary = aria2_summary.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(version.clone()),
            );
        }
        aria2_card = aria2_card.child(aria2_summary);
        aria2_card = aria2_card.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(match aria2_build {
                    Some(build) => format!(
                        "{} · {} · {}",
                        aria2::VERSION,
                        build.target.label(),
                        discover::human_size(build.size)
                    ),
                    None => format!("{} · 当前平台没有固定构建", aria2::VERSION),
                }),
        );
        if !aria2_progress.is_empty() {
            aria2_card = aria2_card
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_primary))
                        .child(aria2_progress),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(layout::PROGRESS_HEIGHT))
                        .rounded(px(radius::SM))
                        .bg(rgb(colors.raised))
                        .child(
                            div()
                                .h_full()
                                .rounded(px(radius::SM))
                                .bg(rgb(colors.fill_primary))
                                .w(relative(aria2_fraction.max(0.001))),
                        ),
                );
        }
        if let Some(message) = aria2_message {
            aria2_card = aria2_card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(message),
            );
        }
        aria2_card = aria2_card.child(div().flex_1());
        aria2_card = aria2_card.child(
            div()
                .h_flex()
                .w_full()
                .items_center()
                .gap(px(space::MD))
                .child(div().flex_1())
                .children(aria2_busy.then(|| chip(colors, "下载中", colors.status_warning)))
                .child(primary_button_when(
                    aria2_label,
                    aria2_can_click,
                    cx,
                    |this, cx| {
                        this.state.start_aria2_install();
                        this.refresh(cx);
                    },
                )),
        );

        // The remapping tool: one universal jar from Fabric's Maven, so there is
        // no platform to pick and no build to miss.
        let tr = &self.state.tiny_remapper;
        let tr_installed = tr.installed.clone();
        let tr_busy = tr.downloading;
        let tr_update = tr.update_available();
        let tr_progress = tr.progress_text();
        let tr_fraction = if tr.progress.1 > 0 {
            tr.progress.0 as f32 / tr.progress.1 as f32
        } else {
            0.0
        };
        let tr_message = tr.message.clone();

        let (tr_label, tr_can_click) = match (tr_installed.is_some(), tr_update) {
            (false, _) => ("下载", true),
            (true, true) => ("更新", true),
            (true, false) => ("更新", false),
        };
        let tr_can_click = tr_can_click && !tr_busy;

        let mut tr_card = div().v_flex().gap(px(space::SM)).p(px(space::LG));
        let tr_summary = div()
            .h_flex()
            .items_center()
            .gap(px(space::MD))
            .child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child("TinyRemapper"),
            )
            .children(
                tr_installed
                    .is_some()
                    .then(|| chip(colors, "已装", colors.status_success)),
            )
            .children(
                (tr_installed.is_some() && tr_update)
                    .then(|| chip(colors, "可更新", colors.status_warning)),
            );
        // The version already opens the caption line below; repeating it here
        // made the narrow column overflow the window edge.
        tr_card = tr_card.child(tr_summary);
        tr_card = tr_card.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(format!(
                    "{} · 通用 JAR · {} · Fabric Maven",
                    tinyremapper::VERSION,
                    discover::human_size(tinyremapper::SIZE)
                )),
        );
        if !tr_progress.is_empty() {
            tr_card = tr_card
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_primary))
                        .child(tr_progress),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(layout::PROGRESS_HEIGHT))
                        .rounded(px(radius::SM))
                        .bg(rgb(colors.raised))
                        .child(
                            div()
                                .h_full()
                                .rounded(px(radius::SM))
                                .bg(rgb(colors.fill_primary))
                                .w(relative(tr_fraction.max(0.001))),
                        ),
                );
        }
        if let Some(message) = tr_message {
            tr_card = tr_card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(message),
            );
        }
        tr_card = tr_card.child(div().flex_1());
        tr_card = tr_card.child(
            div()
                .h_flex()
                .w_full()
                .items_center()
                .gap(px(space::MD))
                .child(div().flex_1())
                .children(tr_busy.then(|| chip(colors, "下载中", colors.status_warning)))
                .child(primary_button_when(
                    tr_label,
                    tr_can_click,
                    cx,
                    |this, cx| {
                        this.state.start_tiny_remapper_install();
                        this.refresh(cx);
                    },
                )),
        );

        // Arthas is optional: the card reads the newest release manifest, so its
        // install can be updated in place. Nothing on the launch path waits for
        // it; only the debug menu consumes the installed copy.
        let ar = &self.state.arthas;
        let ar_installed = ar.installed.clone();
        let ar_busy = ar.downloading;
        let ar_fetching = ar.fetching;
        let ar_update = ar.update_available();
        let ar_progress = ar.progress_text();
        let ar_fraction = if ar.progress.1 > 0 {
            ar.progress.0 as f32 / ar.progress.1 as f32
        } else {
            0.0
        };
        let ar_message = ar.message.clone();
        let ar_latest = ar.latest.clone();
        let ar_latest_error = ar.latest_error.clone();

        // Before the manifest has arrived there is nothing to install whose hash
        // could be checked, so the same button asks for it first.
        let ar_needs_check = ar_latest.is_none();
        let ar_label = if ar_needs_check {
            "检查更新"
        } else if ar_installed.is_none() {
            "安装"
        } else {
            "更新"
        };
        let ar_can_click = !ar_busy
            && !ar_fetching
            && if ar_installed.is_some() && ar_latest.is_some() {
                ar_update
            } else {
                true
            };
        let ar_detail = match (&ar_installed, &ar_latest) {
            (Some(installed), Some(latest)) if ar_update => format!(
                "{installed} → {} · JDK 28 · {} · Aotium/Arthas",
                latest.version,
                discover::human_size(latest.size)
            ),
            (Some(installed), Some(latest)) => format!(
                "{installed} · JDK 28 · {} · Aotium/Arthas",
                discover::human_size(latest.size)
            ),
            (Some(installed), None) => {
                format!("{installed} · JDK 28 · Aotium/Arthas")
            }
            (None, Some(latest)) => format!(
                "{} · JDK 28 · {} · Aotium/Arthas",
                latest.version,
                discover::human_size(latest.size)
            ),
            (None, None) => "JDK 28 · Aotium/Arthas".to_string(),
        };

        let mut arthas_card = div().v_flex().w_full().gap(px(space::SM)).p(px(space::LG));
        let arthas_summary = div()
            .h_flex()
            .items_center()
            .gap(px(space::MD))
            .child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child("Arthas"),
            )
            .children(
                ar_installed
                    .is_some()
                    .then(|| chip(colors, "已装", colors.status_success)),
            )
            .children(
                ar_installed
                    .is_none()
                    .then(|| chip(colors, "未安装", colors.text_secondary)),
            )
            .children(
                (ar_installed.is_some() && ar_update)
                    .then(|| chip(colors, "可更新", colors.status_warning)),
            );
        arthas_card = arthas_card.child(arthas_summary);
        arthas_card = arthas_card.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child("Java 诊断工具，附加到运行中的游戏后在浏览器打开 WebUI，只监听本机 HTTP（不启用 Telnet）。"),
        );
        arthas_card = arthas_card.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(ar_detail),
        );
        if !ar_progress.is_empty() {
            arthas_card = arthas_card
                .child(
                    div()
                        .text_size(px(font::CAPTION))
                        .text_color(rgb(colors.text_primary))
                        .child(ar_progress),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(layout::PROGRESS_HEIGHT))
                        .rounded(px(radius::SM))
                        .bg(rgb(colors.raised))
                        .child(
                            div()
                                .h_full()
                                .rounded(px(radius::SM))
                                .bg(rgb(colors.fill_primary))
                                .w(relative(ar_fraction.max(0.001))),
                        ),
                );
        }
        if ar_fetching {
            arthas_card = arthas_card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child("正在检查 Aotium/Arthas 最新版本…"),
            );
        }
        if let Some(error) = ar_latest_error {
            arthas_card = arthas_card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.status_danger))
                    .child(format!("更新检测失败：{error}")),
            );
        }
        if let Some(message) = ar_message {
            arthas_card = arthas_card.child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(colors.text_secondary))
                    .child(message),
            );
        }
        arthas_card = arthas_card.child(
            div()
                .h_flex()
                .w_full()
                .items_center()
                .gap(px(space::MD))
                .child(div().flex_1())
                .children(ar_busy.then(|| chip(colors, "下载中", colors.status_warning)))
                .child(primary_button_when(
                    ar_label,
                    ar_can_click,
                    cx,
                    move |this, cx| {
                        if ar_needs_check {
                            this.state.start_arthas_check();
                        } else {
                            this.state.start_arthas_install();
                        }
                        this.refresh(cx);
                    },
                )),
        );

        let status = self.state.status.clone();
        div()
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::MD))
            .child(screen_title(colors, "依赖"))
            .child(section_header(colors, "必需品"))
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_stretch()
                    .gap(px(space::MD))
                    .child(div().v_flex().flex_1().min_w(px(0.0)).child(card.h_full()))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(aria2_card.h_full()),
                    )
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(tr_card.h_full()),
                    ),
            )
            .child(section_header(colors, "可选的"))
            .child(arthas_card)
            .child(div().flex_1())
            .child(footer_bar(colors, &status))
    }
}
