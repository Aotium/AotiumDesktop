//! The dependency page: the Java 28 EA JDK, aria2c, TinyRemapper and (on Linux)
//! gamescope under 必需品, and Arthas under 可选的. Each is a compact card instead of a
//! page-filling list — one pinned build, one button — because the launcher
//! offers exactly one of each. The first three are required before a version
//! can be installed, and the download page says which one is missing.
//!
//! Arthas checks its own `release.json` and can be installed or updated in
//! place; the debug menu attaches whatever build is on disk.
//!
//! Every card is a [`DependencyCard`]; the screen only decides what differs.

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

        // The JDK card. One button, three states: nothing installed → download;
        // installed and current → a greyed-out update; installed and behind →
        // an update.
        let java_card = {
            let java = &self.state.pages.java;
            let runtime = java.selected_runtime().cloned();
            let installed = java.is_installed(crate::java::FEATURE);
            let update = java.update_count() > 0;
            let busy = java.stage == JavaStage::Downloading;
            let (label, can_click) = match (runtime.is_some(), installed, update) {
                (false, _, _) => (t!("gui_screens_java_001").to_string(), false),
                (true, false, _) => (t!("gui_screens_java_002").to_string(), true),
                (true, true, true) => (t!("gui_screens_java_003").to_string(), true),
                (true, true, false) => (t!("gui_screens_java_004").to_string(), false),
            };
            let update_action = installed;

            let mut card = DependencyCard::new(
                colors,
                &t!("gui_screens_java_040", arg1 = crate::java::FEATURE),
            );
            if installed {
                card = card.chip(&t!("gui_screens_java_005"), colors.status_success);
            }
            if installed && update {
                card = card.chip(&t!("gui_screens_java_006"), colors.status_warning);
            }
            if let Some(runtime) = &runtime {
                card = card.caption(
                    t!(
                        "gui_screens_java_007",
                        arg1 = runtime.version(),
                        arg2 = discover::human_size(runtime.size)
                    )
                    .to_string(),
                );
            } else {
                card = card.caption(if show_loading || java.stage == JavaStage::Loading {
                    t!("gui_screens_java_008").to_string()
                } else {
                    t!("gui_screens_java_009").to_string()
                });
            }
            let progress = java.progress_text();
            if !progress.is_empty() {
                card = card.progress(&progress, aotium_core::app::fraction(java.progress));
            }
            if let Some(message) = &java.message {
                card = card.note(message.clone());
            }
            card.busy(busy)
                .button(label, can_click && !busy, cx, move |this, cx| {
                    if update_action {
                        this.state.start_java_updates();
                    } else {
                        this.state.start_java_download();
                    }
                    this.refresh(cx);
                })
        };

        // aria2c: same shape, but the pinned build is per platform, so the
        // installed version rides in the title row and the build in a caption.
        let aria2_card = {
            let aria2 = &self.state.pages.aria2;
            let installed = aria2.dep.installed.clone();
            let build = aria2.build;
            let busy = aria2.dep.downloading;
            let update = aria2.update_available();
            let (label, can_click) = match (build.is_some(), installed.is_some(), update) {
                (false, _, _) => (t!("gui_screens_java_010").to_string(), false),
                (true, false, _) => (t!("gui_screens_java_011").to_string(), true),
                (true, true, true) => (t!("gui_screens_java_012").to_string(), true),
                (true, true, false) => (t!("gui_screens_java_013").to_string(), false),
            };

            let mut card = DependencyCard::new(colors, "aria2c");
            if installed.is_some() {
                card = card.chip(&t!("gui_screens_java_014"), colors.status_success);
            }
            if installed.is_some() && update {
                card = card.chip(&t!("gui_screens_java_015"), colors.status_warning);
            }
            if let Some(version) = installed {
                card = card.summary_version(version);
            }
            card = card.caption(match build {
                Some(build) => t!(
                    "gui_screens_java_016",
                    arg1 = aria2::VERSION,
                    arg2 = build.target.label(),
                    arg3 = discover::human_size(build.size)
                )
                .to_string(),
                None => t!("gui_screens_java_017", arg1 = aria2::VERSION).to_string(),
            });
            let progress = aria2.dep.progress_text();
            if !progress.is_empty() {
                card = card.progress(&progress, aotium_core::app::fraction(aria2.dep.progress));
            }
            if let Some(message) = &aria2.dep.message {
                card = card.note(message.clone());
            }
            card.busy(busy)
                .button(label, can_click && !busy, cx, |this, cx| {
                    this.state.start_aria2_install();
                    this.refresh(cx);
                })
        };

        // The remapping tool: one universal jar from Fabric's Maven, so there is
        // no platform to pick and no build to miss.
        let tiny_remapper_card = {
            let tr = &self.state.pages.tiny_remapper;
            let installed = tr.dep.installed.clone();
            let busy = tr.dep.downloading;
            let update = tr.update_available();
            let (label, can_click) = match (installed.is_some(), update) {
                (false, _) => (t!("gui_screens_java_018").to_string(), true),
                (true, true) => (t!("gui_screens_java_019").to_string(), true),
                (true, false) => (t!("gui_screens_java_020").to_string(), false),
            };

            let mut card = DependencyCard::new(colors, "TinyRemapper");
            if installed.is_some() {
                card = card.chip(&t!("gui_screens_java_021"), colors.status_success);
            }
            if installed.is_some() && update {
                card = card.chip(&t!("gui_screens_java_022"), colors.status_warning);
            }
            // The version already opens the caption line; repeating it in the
            // title row made the narrow column overflow the window edge.
            card = card.caption(
                t!(
                    "gui_screens_java_023",
                    arg1 = tinyremapper::VERSION,
                    arg2 = discover::human_size(tinyremapper::SIZE)
                )
                .to_string(),
            );
            let progress = tr.dep.progress_text();
            if !progress.is_empty() {
                card = card.progress(&progress, aotium_core::app::fraction(tr.dep.progress));
            }
            if let Some(message) = &tr.dep.message {
                card = card.note(message.clone());
            }
            card.busy(busy)
                .button(label, can_click && !busy, cx, |this, cx| {
                    this.state.start_tiny_remapper_install();
                    this.refresh(cx);
                })
        };

        // gamescope is Linux-only: one unofficial but pinned AppImage per
        // Linux architecture, verified against the release asset's SHA-256.
        #[cfg(target_os = "linux")]
        let gamescope_card = {
            let gs = &self.state.pages.gamescope;
            let installed = gs.dep.installed.clone();
            let build = gs.build;
            let busy = gs.dep.downloading;
            let update = gs.update_available();
            let (label, can_click) = match (build.is_some(), installed.is_some(), update) {
                (false, _, _) => (t!("gui_screens_java_010").to_string(), false),
                (true, false, _) => (t!("gui_screens_java_011").to_string(), true),
                (true, true, true) => (t!("gui_screens_java_012").to_string(), true),
                (true, true, false) => (t!("gui_screens_java_013").to_string(), false),
            };

            let mut card = DependencyCard::new(colors, "Gamescope");
            if installed.is_some() {
                card = card.chip(&t!("gui_screens_java_014"), colors.status_success);
            }
            if installed.is_some() && update {
                card = card.chip(&t!("gui_screens_java_015"), colors.status_warning);
            }
            if let Some(version) = installed {
                card = card.summary_version(version);
            }
            card = card.caption(match build {
                Some(build) => t!(
                    "gui_screens_java_016",
                    arg1 = gamescope::VERSION,
                    arg2 = build.target.label(),
                    arg3 = discover::human_size(build.size)
                )
                .to_string(),
                None => t!("gui_screens_java_017", arg1 = gamescope::VERSION).to_string(),
            });
            let progress = gs.dep.progress_text();
            if !progress.is_empty() {
                card = card.progress(&progress, aotium_core::app::fraction(gs.dep.progress));
            }
            if let Some(message) = &gs.dep.message {
                card = card.note(message.clone());
            }
            card.busy(busy)
                .button(label, can_click && !busy, cx, |this, cx| {
                    this.state.start_gamescope_install();
                    this.refresh(cx);
                })
        };

        // Arthas is optional: the card reads the newest release manifest, so its
        // install can be updated in place. Nothing on the launch path waits for
        // it; only the debug menu consumes the installed copy. Before the
        // manifest has arrived there is nothing to install whose hash could be
        // checked, so the same button asks for it first.
        let arthas_card = {
            let ar = &self.state.pages.arthas;
            let installed = ar.dep.installed.clone();
            let busy = ar.dep.downloading;
            let fetching = ar.fetching;
            let update = ar.update_available();
            let needs_check = ar.latest.is_none();
            let label = if needs_check {
                t!("gui_screens_java_024").to_string()
            } else if installed.is_none() {
                t!("gui_screens_java_025").to_string()
            } else {
                t!("gui_screens_java_026").to_string()
            };
            let can_click = !busy
                && !fetching
                && if installed.is_some() && !needs_check {
                    update
                } else {
                    true
                };
            let detail = match (&installed, &ar.latest) {
                (Some(installed), Some(latest)) if update => t!(
                    "gui_screens_java_027",
                    installed = installed,
                    arg1 = latest.version,
                    arg2 = discover::human_size(latest.size)
                )
                .to_string(),
                (Some(installed), Some(latest)) => t!(
                    "gui_screens_java_028",
                    installed = installed,
                    arg1 = discover::human_size(latest.size)
                )
                .to_string(),
                (Some(installed), None) => installed.clone(),
                (None, Some(latest)) => t!(
                    "gui_screens_java_029",
                    arg1 = latest.version,
                    arg2 = discover::human_size(latest.size)
                )
                .to_string(),
                (None, None) => t!("gui_screens_java_030").to_string(),
            };

            let mut card = DependencyCard::new(colors, "Arthas");
            if installed.is_some() {
                card = card.chip(&t!("gui_screens_java_031"), colors.status_success);
            } else {
                card = card.chip(&t!("gui_screens_java_032"), colors.text_secondary);
            }
            if installed.is_some() && update {
                card = card.chip(&t!("gui_screens_java_033"), colors.status_warning);
            }
            card = card
                .caption(t!("gui_screens_java_034").to_string())
                .caption(detail);
            let progress = ar.dep.progress_text();
            if !progress.is_empty() {
                card = card.progress(&progress, aotium_core::app::fraction(ar.dep.progress));
            }
            if fetching {
                card = card.note(t!("gui_screens_java_035").to_string());
            }
            if let Some(error) = &ar.latest_error {
                card = card.error(t!("gui_screens_java_036", error = error).to_string());
            }
            if let Some(message) = &ar.dep.message {
                card = card.note(message.clone());
            }
            card.busy(busy)
                .button(label, can_click, cx, move |this, cx| {
                    if needs_check {
                        this.state.start_arthas_check();
                    } else {
                        this.state.start_arthas_install();
                    }
                    this.refresh(cx);
                })
        };

        let essentials_row = div()
            .h_flex()
            .w_full()
            .items_stretch()
            .gap(px(space::MD))
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(java_card.h_full()),
            )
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
                    .child(tiny_remapper_card.h_full()),
            );

        let status = self.state.feed.status.clone();
        div()
            .v_flex()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(space::MD))
            .child(
                div()
                    .id("java-scroll")
                    .v_flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap(px(space::MD))
                    .overflow_y_scroll()
                    .child(screen_title(colors, &t!("gui_screens_java_037")))
                    .child(section_header(colors, &t!("gui_screens_java_038")))
                    .child({
                        #[cfg(target_os = "linux")]
                        {
                            div()
                                .v_flex()
                                .w_full()
                                .gap(px(space::MD))
                                .child(essentials_row)
                                .child(
                                    div()
                                        .h_flex()
                                        .w_full()
                                        .items_stretch()
                                        .gap(px(space::MD))
                                        .child(
                                            div()
                                                .v_flex()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .child(gamescope_card.h_full()),
                                        )
                                        .child(div().flex_1().min_w(px(0.0)))
                                        .child(div().flex_1().min_w(px(0.0))),
                                )
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            essentials_row
                        }
                    })
                    .child(section_header(colors, &t!("gui_screens_java_039")))
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_stretch()
                            .gap(px(space::MD))
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(arthas_card.h_full()),
                            )
                            .child(div().flex_1().min_w(px(0.0)))
                            .child(div().flex_1().min_w(px(0.0))),
                    ),
            )
            .child(footer_bar(colors, &status))
    }
}
