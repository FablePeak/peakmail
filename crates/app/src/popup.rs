//! What floats over a window: menus, sheets and passing notes, and their
//! parts, so that every one of them looks and moves alike.

use crate::ui::prelude::*;
use crate::ui::{Div, ElementId, Enter, FontWeight, SharedString, div, px, svg};

use crate::{
    icons,
    theme::{Theme, tokens},
};

/// Dims the whole window behind a sheet. It lays what is put in it down the
/// middle; the press that closes it is the caller's.
pub(crate) fn scrim(name: &'static str, theme: &Theme) -> Div {
    div()
        .id(name)
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .bg(theme.scrim)
        .enters(name, Enter::Scrim)
}

/// The box of a sheet. It takes the presses on it, or the scrim behind would
/// close it.
pub(crate) fn sheet(name: &'static str, theme: &Theme) -> Div {
    div()
        .id(name)
        .flex()
        .flex_col()
        .rounded(px(tokens::SHEET_RADIUS))
        .bg(theme.elevated)
        .border_1()
        .border_color(theme.border_subtle)
        .shadow(theme.sheet_shadow())
        .occlude()
        .enters(name, Enter::Sheet)
}

/// The box of a menu, or of a list that drops from a field.
pub(crate) fn menu(name: &'static str, theme: &Theme) -> Div {
    div()
        .id(name)
        .flex()
        .flex_col()
        .p_1()
        .rounded(px(tokens::PANE_RADIUS))
        .bg(theme.elevated)
        .border_1()
        .border_color(theme.border_subtle)
        .shadow(theme.menu_shadow())
        .text_size(theme.text_size)
        .occlude()
        .enters(name, Enter::Menu)
}

/// A line of a menu, with nothing in it yet.
pub(crate) fn menu_row(id: impl Into<ElementId>, theme: &Theme) -> Div {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2p5()
        .min_h(px(tokens::MENU_ROW))
        .px_2()
        .rounded(px(tokens::MENU_ROW_RADIUS))
        .text_color(theme.text)
}

/// The same as something to press. One already chosen has a fill of its own,
/// which the pointer does not change.
pub(crate) fn menu_choice(id: impl Into<ElementId>, chosen: bool, theme: &Theme) -> Div {
    menu_row(id, theme)
        .cursor_pointer()
        .when(chosen, |s| s.bg(theme.selected))
        .when(!chosen, |s| s.hover(|s| s.bg(theme.hover)).pressed(|s| s.bg(theme.selected)))
}

/// The mark in front of a menu line's words.
pub(crate) fn menu_icon(icon: &'static str, theme: &Theme) -> crate::ui::Svg {
    svg().path(icon).size(px(16.)).flex_shrink_0().text_color(theme.text_muted)
}

/// Where a menu of choices ticks the one in use; the others keep the space, so
/// that every line's words start in one column.
pub(crate) fn tick(on: bool, theme: &Theme) -> Div {
    div()
        .size(px(16.))
        .flex_shrink_0()
        .children(on.then(|| svg().path(icons::CHECK).size(px(16.)).text_color(theme.accent)))
}

pub(crate) fn menu_divider(theme: &Theme) -> Div {
    div().my_1().mx_2().h(px(1.)).flex_shrink_0().bg(theme.border_subtle)
}

/// What a sheet is about, at the top of it.
pub(crate) fn sheet_title(title: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(tokens::HEADING))
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.text)
        .child(title.into())
}

/// A sheet's buttons, at the bottom right, the one it is for last.
pub(crate) fn sheet_buttons() -> Div {
    div().flex().items_center().justify_end().gap_2().pt_1()
}

/// The kinds of button in a sheet and in Settings.
///
/// An enum rather than a `primary: bool` plus a `.hover()` at the call site:
/// every variant sets its hover exactly once, here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonKind {
    /// The action the pane is for. One per view.
    Primary,
    Secondary,
    /// Leads to something destructive, so it turns red rather than merely
    /// lighting up.
    Danger,
    /// Does it: the last press before something is gone.
    Destructive,
}

pub(crate) fn button(id: impl Into<ElementId>, theme: &Theme, kind: ButtonKind) -> Div {
    let base = div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .h(px(tokens::CONTROL_HEIGHT))
        .px_3()
        .rounded(px(tokens::CONTROL_RADIUS))
        .cursor_pointer();

    match kind {
        ButtonKind::Primary => base
            .bg(theme.primary)
            .text_color(theme.on_primary)
            .hover(|s| s.bg(theme.primary_hover))
            .pressed(|s| s.bg(theme.primary).opacity(0.85)),
        ButtonKind::Destructive => base
            .bg(theme.red)
            .text_color(theme.text_on_accent)
            .hover(|s| s.opacity(0.9))
            .pressed(|s| s.opacity(0.75)),
        ButtonKind::Secondary | ButtonKind::Danger => {
            let ink = if kind == ButtonKind::Danger { theme.red } else { theme.text };
            base.border_1()
                .border_color(theme.border)
                .text_color(theme.text)
                .hover(|s| s.bg(theme.hover).text_color(ink))
                .pressed(|s| s.bg(theme.selected))
        }
    }
}
