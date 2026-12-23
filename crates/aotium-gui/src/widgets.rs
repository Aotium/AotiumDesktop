//! Small shared widgets used by every screen.

use std::collections::VecDeque;
use std::rc::Rc;

use super::*;

// ---- shared widgets ----

/// Show the complete value when a single-line text element is ellipsized.
pub(crate) fn full_text_tooltip(
    text: impl Into<String>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |window, cx| {
        let tooltip_text = text.clone();
        gpui_kit::component::tooltip::Tooltip::element(move |_, cx| {
            div()
                // Tooltip views render in the window overlay, outside the app
                // root's inherited text style. Carry both embedded font faces
                // and their fallback chain explicitly so CJK does not fall back
                // to a host font (or lose its foreground glyph).
                .font(theme::text_font())
                .text_size(px(font::CAPTION))
                .line_height(relative(font::LINE_HEIGHT_CAPTION))
                .text_color(rgb(theme::colors(cx).text_primary))
                .max_w(px(520.0))
                .child(tooltip_text.clone())
        })
        .build(window, cx)
    }
}

/// One auto-following log pane's scrolling state.
///
/// Follows the newest line while it is pinned to the bottom; scrolling up stops
/// that, returning to the bottom re-arms it. The two panes that use it (home
/// and install) each own one instead of three loose fields.
pub(crate) struct LogView {
    pub(crate) scroll: ScrollHandle,
    follow: bool,
    seen: Pixels,
    /// Folded down to its heading. The state lives here, with the pane it
    /// belongs to, so each screen remembers its own.
    collapsed: bool,
}

impl Default for LogView {
    fn default() -> Self {
        Self {
            scroll: ScrollHandle::default(),
            follow: true,
            seen: px(0.0),
            collapsed: false,
        }
    }
}

impl LogView {
    pub(crate) fn collapsed(&self) -> bool {
        self.collapsed
    }

    pub(crate) fn toggle(&mut self) {
        self.collapsed = !self.collapsed;
    }
    /// Update the follow state for this frame.
    ///
    /// GPUI stores the offset as a negative distance from the top, so it is
    /// flipped before comparing with the (positive) maximum.
    fn track(&mut self) {
        let offset = -self.scroll.offset().y;
        let max = self.scroll.max_offset().y;
        let at_bottom = offset >= max - px(2.0);
        if at_bottom {
            self.follow = true;
        } else if offset < self.seen {
            // Only an upward move is the user's doing; our own scroll to the
            // bottom must not switch following off again.
            self.follow = false;
        }
        self.seen = offset;
        if self.follow {
            // Re-assert every frame: the new content height is only known after
            // this frame's layout, so checking the previous max would scroll one
            // frame late.
            self.scroll.scroll_to_bottom();
        }
    }
}

/// Which screen's log pane a control belongs to.
///
/// The click handler is `'static`, so it cannot carry the `&mut LogView` the
/// pane was drawn from; it names the screen instead and the launcher hands the
/// view back.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LogPane {
    Home,
    Install,
    Mods,
}

impl Launcher {
    fn log_view_mut(&mut self, pane: LogPane) -> &mut LogView {
        match pane {
            LogPane::Home => &mut self.views.home.log,
            LogPane::Install => &mut self.views.download.log,
            LogPane::Mods => &mut self.views.mods.log,
        }
    }

    fn toggle_log(&mut self, pane: LogPane, cx: &mut Context<Self>) {
        self.log_view_mut(pane).toggle();
        cx.notify();
    }
}

/// The scrolling log pane shared by the home screen and the install screen.
///
/// The heading carries one control on its right end: folding the pane down to
/// nothing but that heading. Each screen owns its own [`LogView`], so the state
/// is per pane.
pub(crate) fn log_pane(
    colors: &'static color::Palette,
    cx: &mut Context<Launcher>,
    pane: LogPane,
    id: &str,
    title: impl AsRef<str>,
    lines: &VecDeque<String>,
    view: &mut LogView,
) -> AnyElement {
    let title = title.as_ref();
    view.track();
    let collapsed = view.collapsed();
    let focused = focus::register_row(cx, move |this: &mut Launcher, cx| {
        this.toggle_log(pane, cx);
    });
    let toggle = div()
        .id(format!("log-fold-{id}"))
        .h_flex()
        .items_center()
        .px(px(space::XS))
        .text_size(px(font::CAPTION))
        .line_height(relative(font::LINE_HEIGHT_CAPTION))
        .text_color(rgb(if focused {
            colors.text_accent
        } else {
            colors.text_secondary
        }))
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(colors.hover)))
        .on_click(
            cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                this.toggle_log(pane, cx);
            }),
        )
        .child(if collapsed {
            t!("gui_widgets_001").to_string()
        } else {
            t!("gui_widgets_002").to_string()
        });
    let heading = section_header_with(colors, title, div().flex_1(), toggle);

    if collapsed {
        // Heading only. The strip that holds the pane sets its own height, so a
        // collapsed pane must not keep reserving it.
        return div()
            .v_flex()
            .w_full()
            .min_w(px(0.0))
            .child(heading)
            .into_any_element();
    }

    let scroll = &view.scroll;
    let mut body = div()
        .id(id.to_string())
        .v_flex()
        .gap(px(space::XXS))
        .p(px(space::MD))
        .size_full()
        .min_h(px(0.0))
        .track_scroll(scroll)
        .overflow_y_scroll();
    if lines.is_empty() {
        body = body.child(
            div()
                .text_size(px(font::BODY))
                .text_color(rgb(colors.text_secondary))
                .child(t!("gui_widgets_003").to_string()),
        );
    }
    for line in lines.iter().rev().take(200).rev() {
        body = body.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(line.clone()),
        );
    }
    // The scrollbar belongs to a non-scrolling shell around the list: as a child
    // of the scrolling element it would scroll away with the content.
    let shell = div().relative().size_full().child(body).child(
        div().absolute().inset_0().child(
            Scrollbar::vertical(scroll)
                .mode(ScrollbarMode::Always)
                .viewport_from_layout(),
        ),
    );
    div()
        .v_flex()
        .w_full()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_1()
        .h_full()
        .child(heading)
        .child(div().flex_1().min_h(px(0.0)).child(shell))
        .into_any_element()
}

/// A section heading: a quiet label over a single hairline.
///
/// Sections replace the old bordered cards. They keep the same semantic
/// grouping without painting a container, so the page reads as one surface.
pub(crate) fn section_header(colors: &'static color::Palette, title: impl AsRef<str>) -> Div {
    section_header_icon(colors, None, title)
}

/// A section heading that opens with an icon.
///
/// The icon is set in the same quiet tone as the label: it is there to be
/// recognised at a glance on a page of near-identical headings, not to compete
/// with the content under it. It is 24 px, the height of the caption line, so
/// the heading keeps its height.
fn section_header_icon(
    colors: &'static color::Palette,
    icon: Option<crate::icons::Icon>,
    title: impl AsRef<str>,
) -> Div {
    let title = title.as_ref();
    let mut header = div()
        .h_flex()
        .items_center()
        .gap(px(space::MD))
        .pb(px(space::SM))
        .border_b(px(stroke::THIN))
        .border_color(rgb(colors.border_default));
    if let Some(icon) = icon {
        header = header.child(crate::icons::icon(icon, colors.text_secondary));
    }
    header.child(
        div()
            .text_size(px(font::CAPTION))
            .line_height(relative(font::LINE_HEIGHT_CAPTION))
            .font_weight(FontWeight(weight::SEMIBOLD))
            .text_color(rgb(colors.text_secondary))
            .child(title.to_string()),
    )
}

/// A section heading with a control on its right end.
fn section_header_with(
    colors: &'static color::Palette,
    title: impl AsRef<str>,
    spacer: Div,
    trailing: impl IntoElement,
) -> Div {
    section_header(colors, title).child(spacer).child(trailing)
}

/// A panel whose height follows its content (no fixed body height).
pub(crate) fn panel_fit(
    colors: &'static color::Palette,
    title: impl AsRef<str>,
    body: impl IntoElement,
) -> impl IntoElement {
    panel_fit_icon(colors, None, title, body)
}

/// A content-height panel whose heading opens with an icon.
///
/// The settings page is four headings of the same weight; the icons are what
/// make them recognisable before the words are read.
pub(crate) fn panel_fit_icon(
    colors: &'static color::Palette,
    icon: Option<crate::icons::Icon>,
    title: impl AsRef<str>,
    body: impl IntoElement,
) -> impl IntoElement {
    div()
        .v_flex()
        .w_full()
        // Panels always sit in a row, and a long value inside one must not
        // widen it: without this the panel refuses to shrink below the widest
        // unbreakable run it contains and pushes its neighbours out of the
        // window.
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_shrink_0()
        .child(section_header_icon(colors, icon, title))
        .child(body)
}

pub(crate) fn panel(
    colors: &'static color::Palette,
    title: impl AsRef<str>,
    body: impl IntoElement,
    grow: bool,
) -> impl IntoElement {
    let mut outer = div().v_flex().w_full().min_w(px(0.0)).min_h(px(0.0));
    outer = if grow {
        outer.flex_1().h_full()
    } else {
        outer.h(px(layout::PANEL_HEIGHT))
    };
    outer
        .child(section_header(colors, title))
        .child(div().flex_1().min_h(px(0.0)).child(body))
}

/// The keyboard-focus outline for a slider.
///
/// It is drawn behind the slider and outside its bounds, so it never paints a
/// border through the thumb at a stop. The parent must be `relative()`.
pub(crate) fn slider_focus_frame(colors: &'static color::Palette, focused: bool) -> Option<Div> {
    focused.then(|| {
        div()
            .absolute()
            .top(px(-4.0))
            .bottom(px(-4.0))
            .left(px(-4.0))
            .right(px(-4.0))
            .border(px(stroke::THIN))
            .border_color(rgb(colors.border_focus))
            .rounded(px(radius::SM))
    })
}

/// The quiet "nothing here" mark for a list with no rows.
///
/// A list that is empty says so with the glyph instead of a sentence: the
/// picture is read at a glance and costs no line of text. It fills the space
/// the rows would have used, so it sits in the middle of the panel.
pub(crate) fn empty_mark(colors: &'static color::Palette) -> impl IntoElement {
    div()
        .flex_1()
        .w_full()
        .h_flex()
        .items_center()
        .justify_center()
        .child(crate::icons::icon_scaled(
            crate::icons::Icon::Inbox,
            colors.text_secondary,
            2.0,
        ))
}

pub(crate) fn chip(
    colors: &'static color::Palette,
    label: impl AsRef<str>,
    color: u32,
) -> impl IntoElement {
    let label = label.as_ref();
    div()
        .px(px(space::XS))
        .text_size(px(font::CAPTION))
        .line_height(relative(font::LINE_HEIGHT_CAPTION))
        .text_color(rgb(color))
        .border(px(stroke::THIN))
        .border_color(rgb(colors.border_default))
        .child(label.to_string())
}

/// The progress strip under a dependency card's caption.
pub(crate) fn progress_bar(colors: &'static color::Palette, fraction: f32) -> impl IntoElement {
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
        )
}

/// A row of mutually exclusive tabs: the version filter, the Modrinth
/// mod/pack switch, the music source and the sidebar presentation.
///
/// Four screens had hand-rolled this control, and the selected tab already
/// looked different on the music page than on the other three. This is the
/// version three of them used.
pub(crate) fn segmented<T: Copy + PartialEq + 'static, S: AsRef<str>>(
    colors: &'static color::Palette,
    id_prefix: &str,
    options: &[(T, S)],
    picked: T,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>, T) + 'static,
) -> impl IntoElement {
    let action = Rc::new(action);
    let mut bar = div().h_flex().items_center().gap(px(space::XS));
    for (value, label) in options {
        let label = label.as_ref();
        let value = *value;
        let selected = value == picked;
        let action = action.clone();
        let focused = crate::focus::register_row(cx, {
            let action = action.clone();
            move |this, cx| action(this, cx, value)
        });
        bar = bar.child(
            div()
                .id(format!("{id_prefix}-{label}"))
                .px(px(space::MD))
                .py(px(space::SM))
                .cursor_pointer()
                .hover(move |style| style.bg(rgb(colors.hover)))
                .bg(rgb(if selected {
                    colors.fill_primary
                } else if focused {
                    colors.hover
                } else {
                    colors.canvas
                }))
                .text_color(rgb(if selected {
                    colors.text_on_fill
                } else {
                    colors.text_secondary
                }))
                .text_size(px(font::CAPTION))
                .on_click(
                    cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                        action(this, cx, value);
                    }),
                )
                .child(label.to_string()),
        );
    }
    bar
}

/// One card per dependency: title, chips, captions, progress and the button
/// that acts on it.
///
/// The 依赖 page draws four of these (the JDK, aria2c, TinyRemapper and
/// Arthas) and they used to be four copies of the same layout. What is left for
/// the screen to decide is what actually differs: which chips are lit, what the
/// captions say, and what the button calls.
pub(crate) struct DependencyCard {
    colors: &'static color::Palette,
    /// The title row, grown chip by chip before the card is finished.
    summary: Div,
    /// Everything under the title: captions, progress, notes.
    lines: Div,
    busy: bool,
}

impl DependencyCard {
    pub(crate) fn new(colors: &'static color::Palette, title: impl AsRef<str>) -> Self {
        Self {
            colors,
            summary: div().h_flex().items_center().gap(px(space::MD)).child(
                div()
                    .text_size(px(font::BODY))
                    .text_color(rgb(colors.text_primary))
                    .child(title.as_ref().to_string()),
            ),
            lines: div().v_flex().gap(px(space::SM)),
            busy: false,
        }
    }

    /// A state chip beside the title (`已装`, `可更新`, …).
    pub(crate) fn chip(mut self, label: impl AsRef<str>, color: u32) -> Self {
        self.summary = self.summary.child(chip(self.colors, label, color));
        self
    }

    /// A version that reads as part of the title row rather than a caption.
    pub(crate) fn summary_version(mut self, version: impl Into<SharedString>) -> Self {
        self.summary = self.summary.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(self.colors.text_secondary))
                .child(version.into()),
        );
        self
    }

    /// A secondary caption line: build, size, install target.
    pub(crate) fn caption(mut self, text: impl Into<SharedString>) -> Self {
        self.lines = self.lines.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(self.colors.text_secondary))
                .child(text.into()),
        );
        self
    }

    /// The running download: its numbers and the bar they measure.
    pub(crate) fn progress(mut self, text: &str, fraction: f32) -> Self {
        self.lines = self
            .lines
            .child(
                div()
                    .text_size(px(font::CAPTION))
                    .text_color(rgb(self.colors.text_primary))
                    .child(text.to_string()),
            )
            .child(progress_bar(self.colors, fraction));
        self
    }

    /// A quiet extra line: the last result, or a check in flight.
    pub(crate) fn note(mut self, text: impl Into<SharedString>) -> Self {
        self.lines = self.lines.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(self.colors.text_secondary))
                .child(text.into()),
        );
        self
    }

    /// A line that reports a failure.
    pub(crate) fn error(mut self, text: impl Into<SharedString>) -> Self {
        self.lines = self.lines.child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(self.colors.status_danger))
                .child(text.into()),
        );
        self
    }

    /// Whether the card is downloading right now (lights the `下载中` chip).
    pub(crate) fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    /// Close the card with its one button.
    pub(crate) fn button(
        self,
        label: impl AsRef<str>,
        enabled: bool,
        cx: &mut Context<Launcher>,
        action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
    ) -> Div {
        let colors = self.colors;
        div()
            .v_flex()
            .w_full()
            .gap(px(space::SM))
            .p(px(space::LG))
            .child(self.summary)
            .child(self.lines)
            .child(div().flex_1())
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(space::MD))
                    .child(div().flex_1())
                    .children(self.busy.then(|| {
                        chip(
                            colors,
                            t!("gui_widgets_004").to_string(),
                            colors.status_warning,
                        )
                    }))
                    .child(primary_button_when(label, enabled, cx, action)),
            )
    }
}

pub(crate) fn screen_title(
    colors: &'static color::Palette,
    text: impl AsRef<str>,
) -> impl IntoElement {
    let text = text.as_ref();
    div()
        .h_flex()
        .items_center()
        .gap(px(space::MD))
        .pt(px(space::XS))
        .pb(px(space::XS))
        .child(
            div()
                .text_size(px(font::TITLE))
                .line_height(relative(font::LINE_HEIGHT_TITLE))
                .font_weight(FontWeight(weight::SEMIBOLD))
                .text_color(rgb(colors.text_primary))
                .child(text.to_string()),
        )
}

pub(crate) fn footer_bar(colors: &'static color::Palette, status: impl AsRef<str>) -> Div {
    let status = status.as_ref();
    div()
        .h_flex()
        .items_center()
        .gap(px(space::MD))
        .pt(px(space::SM))
        .border_t(px(stroke::THIN))
        .border_color(rgb(colors.border_default))
        .text_size(px(font::CAPTION))
        .child(
            // The status is usually a path, so it can be longer than the
            // window: a flex item never shrinks below its min-content width
            // without `min_w(0)`, and the row then pushes the buttons past
            // the right edge. Let it shrink and ellipsize instead.
            div()
                .id("footer-status")
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .tooltip(full_text_tooltip(status.to_owned()))
                .text_color(rgb(colors.text_accent))
                .child(status.to_string()),
        )
}

pub(crate) fn field(
    colors: &'static color::Palette,
    label: impl AsRef<str>,
    value: String,
) -> impl IntoElement {
    let label = label.as_ref();
    div()
        .h_flex()
        // A wrapped value makes the row two lines tall; keep the label on the
        // first one so the column reads like every other row.
        .items_start()
        .gap(px(space::MD))
        .child(
            div()
                .w(px(layout::LABEL_WIDTH))
                .flex_shrink_0()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(label.to_string()),
        )
        .child(
            div()
                .h_flex()
                .flex_wrap()
                .items_start()
                .flex_1()
                // A flex item may not shrink below its min-content width, and
                // a main class is one unbreakable token: without this the row
                // grew past the panel and the value was clipped instead of
                // wrapping. The label above is pinned, so the value always
                // starts at the same offset.
                .min_w(px(0.0))
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_primary))
                .children(
                    split_at_dots(&value)
                        .into_iter()
                        .map(|part| div().min_w(px(0.0)).child(part)),
                ),
        )
}

/// `net.minecraft.client.main.Main` → `["net.", "minecraft.", "client.",
/// "main.", "Main"]`.
///
/// A Java class name has no spaces, so the line wrapper would otherwise break
/// in the middle of an identifier. The dots are where the name already reads in
/// parts; each part becomes its own flex item, the row wraps between them, and a
/// single part that is still too wide shrinks and breaks inside itself.
fn split_at_dots(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for character in value.chars() {
        current.push(character);
        if character == '.' {
            parts.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

pub(crate) fn choice_row(
    title: String,
    subtitle: String,
    selected: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    let colors = theme::colors(cx);
    let action = Rc::new(action);
    let focused = crate::focus::register_row(cx, {
        let action = action.clone();
        move |this, cx| action(this, cx)
    });
    div()
        .id(crate::focus::widget_id(cx, &format!("choice-{title}")))
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(colors.hover)))
        .v_flex()
        .gap(px(space::XXS))
        .px(px(space::SM))
        .py(px(space::SM))
        .border_b(px(stroke::THIN))
        .border_color(rgb(if focused {
            colors.border_focus
        } else {
            colors.border_default
        }))
        .bg(rgb(if focused {
            colors.hover
        } else if selected {
            colors.selected
        } else {
            colors.canvas
        }))
        .on_click(
            cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                action(this, cx);
            }),
        )
        .child(
            div()
                .text_size(px(font::BODY))
                .text_color(rgb(if selected {
                    colors.text_accent
                } else {
                    colors.text_primary
                }))
                .child(title),
        )
        .child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(subtitle),
        )
}

/// A one-line checkbox: a filled square plus a label, toggled by clicking it.
///
/// Drawn from plain divs like `choice_row`; Tab reaches it like any other row.
pub(crate) fn checkbox(
    label: impl AsRef<str>,
    checked: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    let label = label.as_ref();
    let colors = theme::colors(cx);
    let action = Rc::new(action);
    let focused = crate::focus::register_row(cx, {
        let action = action.clone();
        move |this, cx| action(this, cx)
    });
    div()
        .id(crate::focus::widget_id(cx, &format!("checkbox-{label}")))
        .h_flex()
        .items_center()
        .gap(px(space::MD))
        .py(px(space::SM))
        .cursor_pointer()
        .bg(rgb(if focused {
            colors.selected
        } else {
            colors.canvas
        }))
        .on_click(
            cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                action(this, cx);
            }),
        )
        .child(
            div()
                .w(px(layout::CHECKBOX))
                .h(px(layout::CHECKBOX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(radius::SM))
                .bg(rgb(if checked {
                    colors.fill_primary
                } else {
                    colors.raised
                }))
                .text_size(px(font::CAPTION))
                .text_color(rgb(if checked {
                    colors.text_on_fill
                } else {
                    colors.text_secondary
                }))
                .child(if checked { "✓" } else { "" }),
        )
        .child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(if checked {
                    colors.text_primary
                } else {
                    colors.text_secondary
                }))
                .child(label.to_string()),
        )
}

/// A checkbox that cannot be toggled: same geometry and label, muted colors,
/// no cursor, no hover, no focus row and no click handler.
///
/// Used where a setting is decided by another one (disabling the sandbox makes
/// the X11 filter moot, since the filter only exists on the sandbox launch
/// path). Keeping the row in place rather than hiding it means the state the
/// user last chose stays visible while it cannot be changed.
#[cfg(target_os = "linux")]
pub(crate) fn checkbox_disabled(
    label: impl AsRef<str>,
    checked: bool,
    cx: &mut Context<Launcher>,
) -> impl IntoElement {
    let label = label.as_ref();
    let colors = theme::colors(cx);
    div()
        .id(crate::focus::widget_id(cx, &format!("checkbox-{label}")))
        .h_flex()
        .items_center()
        .gap(px(space::MD))
        .py(px(space::SM))
        .bg(rgb(colors.canvas))
        .child(
            div()
                .w(px(layout::CHECKBOX))
                .h(px(layout::CHECKBOX))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(radius::SM))
                .bg(rgb(colors.raised))
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(if checked { "✓" } else { "" }),
        )
        .child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(label.to_string()),
        )
}

/// Shared button geometry; the variants only choose semantic colors.
///
/// A disabled button keeps its slot and its label but drops the cursor, the
/// hover style and the click handler, and falls back to the raised surface —
/// so "greyed out, nothing to do" keeps the shape of "available".
fn action_button(
    label: impl AsRef<str>,
    kind: ButtonKind,
    enabled: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    let label = label.as_ref();
    let colors = theme::colors(cx);
    let action = Rc::new(action);
    let focused = enabled
        && crate::focus::register(
            cx,
            {
                let action = action.clone();
                Rc::new(move |this, _window, cx| action(this, cx))
            },
            None,
            None,
        );
    let (background, border, foreground, hover) = match (kind, enabled) {
        (_, false) => (
            colors.canvas,
            colors.border_default,
            colors.text_secondary,
            colors.canvas,
        ),
        (ButtonKind::Primary, true) => (
            colors.fill_primary,
            colors.fill_primary,
            colors.text_on_fill,
            colors.fill_primary_hover,
        ),
        (ButtonKind::Neutral, true) => (
            colors.canvas,
            colors.border_default,
            colors.text_primary,
            colors.hover,
        ),
        (ButtonKind::Danger, true) => (
            colors.canvas,
            colors.border_default,
            colors.status_danger,
            colors.hover,
        ),
    };
    let mut button = div()
        .id(crate::focus::widget_id(cx, label))
        .h_flex()
        // A button keeps its size; only the status text next to it gives way.
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .min_h(px(layout::CONTROL_HEIGHT))
        .px(px(space::LG))
        .py(px(space::SM))
        .rounded(px(radius::SM))
        .border(px(stroke::THIN))
        .border_color(rgb(if focused { colors.border_focus } else { border }))
        .bg(rgb(if focused { hover } else { background }))
        .text_size(px(font::BODY))
        .text_color(rgb(foreground))
        .font_weight(FontWeight(weight::MEDIUM));
    if enabled {
        button = button
            .cursor_pointer()
            .hover(move |style| style.bg(rgb(hover)))
            .on_click(
                cx.listener(move |this: &mut Launcher, _event, _window, cx| {
                    action(this, cx);
                }),
            );
    }
    button.child(label.to_string())
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Neutral,
    Danger,
}

pub(crate) fn button(
    label: impl AsRef<str>,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    action_button(label, ButtonKind::Neutral, true, cx, action)
}

/// A neutral button that greys out instead of disappearing.
pub(crate) fn button_when(
    label: impl AsRef<str>,
    enabled: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    action_button(label, ButtonKind::Neutral, enabled, cx, action)
}

pub(crate) fn primary_button(
    label: impl AsRef<str>,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    action_button(label, ButtonKind::Primary, true, cx, action)
}

/// A primary button that greys out instead of disappearing.
pub(crate) fn primary_button_when(
    label: impl AsRef<str>,
    enabled: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    action_button(label, ButtonKind::Primary, enabled, cx, action)
}

pub(crate) fn danger_button(
    label: impl AsRef<str>,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    action_button(label, ButtonKind::Danger, true, cx, action)
}
