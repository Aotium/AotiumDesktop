//! Elements shared by the two halves of the Modrinth page.
//!
//! The mod and modpack tabs are the same browser with different subjects: a
//! search field, a scrolling list of projects whose rows are an icon, a title, a
//! one-line description and a download count, and a details panel with a header
//! and a list of versions. They used to be two copies of that layout, so every
//! row change had to be made twice and the two tabs slowly drifted apart. The
//! shape lives here once; [`mods`](super::mods) and
//! [`modpacks`](super::modpacks) only supply the state and the click action.

use crate::widgets::*;
use crate::*;

/// Modrinth project icons are square; the list and the letter tile share this.
const ICON: f32 = 40.0;

/// The letter tile shown while an icon loads and when it cannot be loaded.
pub(super) fn letter_tile(colors: &'static color::Palette, initial: &str) -> AnyElement {
    div()
        .w(px(ICON))
        .h(px(ICON))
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

/// The decoded project icon, or its letter tile when there is none (yet).
pub(super) fn avatar(
    icon: Option<Arc<Image>>,
    colors: &'static color::Palette,
    initial: &str,
) -> AnyElement {
    match icon {
        Some(image) => img(image)
            .w(px(ICON))
            .h(px(ICON))
            .object_fit(ObjectFit::Cover)
            .rounded(px(radius::SM))
            .into_any_element(),
        None => letter_tile(colors, initial),
    }
}

/// The search field and its button.
///
/// The mod tab stacks the instance picker above this row; the modpack tab has
/// no instance and puts this row directly in its panel.
pub(super) fn search_row(
    search: &Entity<InputState>,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    div()
        .h_flex()
        .items_center()
        .gap(px(space::MD))
        .child(
            div().flex_1().min_w(px(0.0)).child(
                Input::new(search)
                    .appearance(true)
                    .text_size(px(font::BODY)),
            ),
        )
        .child(primary_button(&t!("gui_screens_modrinth_001"), cx, action))
}

/// One project row in the results list.
#[allow(clippy::too_many_arguments)]
pub(super) fn hit_row(
    colors: &'static color::Palette,
    prefix: &str,
    index: usize,
    avatar: AnyElement,
    title: String,
    description: String,
    downloads: u64,
    picked: bool,
    focused: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    div()
        .id(format!("{prefix}-hit-{index}"))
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
        .on_click(cx.listener(move |this: &mut Launcher, _event, _window, cx| action(this, cx)))
        .child(div().w(px(ICON)).h(px(ICON)).flex_shrink_0().child(avatar))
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
                        .id(format!("{prefix}-description-{index}"))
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
                .child(t!("gui_screens_modrinth_002", downloads = downloads).to_string()),
        )
}

/// A result list plus its always-visible scrollbar.
pub(super) fn results_shell(scroll: &ScrollHandle, results: impl IntoElement) -> impl IntoElement {
    div()
        .relative()
        .flex_1()
        .w_full()
        .min_h(px(0.0))
        .child(results)
        .child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(scroll)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        )
}

/// The "nothing selected yet" body of a details panel.
pub(super) fn detail_empty(
    colors: &'static color::Palette,
    text: impl AsRef<str>,
) -> impl IntoElement {
    let text = text.as_ref();
    div()
        .p(px(space::LG))
        .text_size(px(font::CAPTION))
        .text_color(rgb(colors.text_secondary))
        .child(text.to_string())
}

/// Title, description and metadata lines above a details panel's version list.
pub(super) fn detail_header(
    colors: &'static color::Palette,
    title: String,
    description: String,
    meta: String,
) -> impl IntoElement {
    div()
        .v_flex()
        .gap(px(space::XXS))
        .child(
            div()
                .text_size(px(font::BODY))
                .text_color(rgb(colors.text_primary))
                .child(title),
        )
        .child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(description),
        )
        .child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(meta),
        )
}

/// One version row in a details panel.
#[allow(clippy::too_many_arguments)]
pub(super) fn version_row(
    colors: &'static color::Palette,
    prefix: &str,
    index: usize,
    label: String,
    trailing: String,
    label_size: f32,
    picked: bool,
    focused: bool,
    cx: &mut Context<Launcher>,
    action: impl Fn(&mut Launcher, &mut Context<Launcher>) + 'static,
) -> impl IntoElement {
    div()
        .id(format!("{prefix}-{index}"))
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
        .on_click(cx.listener(move |this: &mut Launcher, _event, _window, cx| action(this, cx)))
        .child(
            div()
                .id(format!("{prefix}-label-{index}"))
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .tooltip(full_text_tooltip(label.clone()))
                .text_size(px(label_size))
                .text_color(rgb(if picked {
                    colors.text_accent
                } else {
                    colors.text_primary
                }))
                .child(label),
        )
        .child(
            div()
                .text_size(px(font::CAPTION))
                .text_color(rgb(colors.text_secondary))
                .child(trailing),
        )
}

/// Modrinth's release channel in the launcher's language.
pub(super) fn release_label(kind: &str) -> String {
    match kind {
        "release" => t!("gui_screens_modrinth_003").to_string(),
        "beta" => "Beta".to_string(),
        "alpha" => "Alpha".to_string(),
        _ => t!("gui_screens_modrinth_004").to_string(),
    }
}
