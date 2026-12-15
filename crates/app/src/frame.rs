//! The edge of a window, on the desktops that leave drawing it to the app.
//!
//! The Mac frames every window itself, and so do some Linux desktops. GNOME on
//! Wayland does not: an app there is handed a bare rectangle, and whatever it
//! does not draw — the title bar, the close button, the border you resize by,
//! the shadow — is simply not there. So Spool asks to draw its own on every
//! Linux desktop, which also lets the mailbox's toolbar be its title bar, as
//! it is on the Mac.
//!
//! Asking is not being given. A tiling window manager answers that it will
//! draw the frame, and so does X11 with nothing compositing, so everything
//! here turns on what the window says it got ([`Window::window_decorations`])
//! and never on which desktop this is. Where the system draws the frame, which
//! is always on the Mac, every function here hands back what it was given.

use std::cell::Cell;

use gpui::{
    AnyElement, App, Bounds, BoxShadow, CursorStyle, Decorations, Div, Entity, InteractiveElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Render, ResizeEdge, SharedString, Size,
    Stateful, Tiling, Window, WindowHandle, WindowOptions, div, hsla, point, prelude::*, px, size,
    svg,
};

use crate::{
    chrome::HEADER_HEIGHT,
    icons,
    menus::CloseWindow,
    theme::{Theme, ThemeAccess},
};

/// What the desktop knows the app as. It is how GNOME finds the name and icon
/// to show for a window, so it has to match the name of the `.desktop` file.
pub(crate) const APP_ID: &str = "com.joedesigns.spool";

/// The margin around the window that the shadow falls in. It is also what the
/// pointer grabs to resize by, so it is as wide as something you have to hit.
const MARGIN: f32 = 12.;

/// How far along each side a corner's grip reaches.
const CORNER_GRIP: f32 = 20.;

/// The radius of the window's two top corners.
const RADIUS: f32 = 10.;

/// The strip across the top of a window.
pub enum TitleBar {
    /// The window's own toolbar is its title bar: it calls [`handle`] and
    /// [`controls`] itself.
    Toolbar,
    /// A plain strip with the window's title in it.
    Titled(SharedString),
    /// A strip with nothing but the close button, on a window whose size is
    /// fixed.
    Fixed,
}

/// Opens a window that is ready to be framed. Every window goes through here.
pub fn open<V: 'static + Render>(
    cx: &mut App,
    mut options: WindowOptions,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> anyhow::Result<WindowHandle<V>> {
    let linux = cfg!(any(target_os = "linux", target_os = "freebsd"));
    if linux {
        options.app_id = Some(APP_ID.into());
        options.window_decorations = Some(gpui::WindowDecorations::Client);
        // The margin the shadow falls in is part of the window, and has to
        // show what is behind it.
        options.window_background = gpui::WindowBackgroundAppearance::Transparent;
    }
    // gpui gives the title to X11 but not to Wayland, where a window without
    // one is a blank in the window switcher.
    let title = options.titlebar.as_ref().and_then(|bar| bar.title.clone());

    cx.open_window(options, |window, cx| {
        if linux {
            window.set_window_title(title.as_ref().map_or("Spool", |title| title.as_ref()));
        }
        // The desktop's answer about who draws the frame arrives as a change
        // of appearance, and gpui does not redraw for one of those.
        window.observe_window_appearance(|window, _| window.refresh()).detach();
        build(window, cx)
    })
}

/// Which edges are against something, when the frame is ours to draw.
fn ours(window: &Window) -> Option<Tiling> {
    match window.window_decorations() {
        Decorations::Server => None,
        Decorations::Client { tiling } => Some(tiling),
    }
}

/// The margin each side keeps: none where the window is against something.
fn margins(tiling: Tiling) -> [f32; 4] {
    [tiling.top, tiling.right, tiling.bottom, tiling.left].map(|tiled| if tiled { 0. } else { MARGIN })
}

/// How much room a window's contents have.
///
/// Not [`Window::viewport_size`], which counts the margin the shadow is in.
pub fn content_size(window: &Window) -> Size<Pixels> {
    let outer = window.viewport_size();
    let Some(tiling) = ours(window) else { return outer };
    let [top, right, bottom, left] = margins(tiling);
    size(outer.width - px(left + right), outer.height - px(top + bottom))
}

/// The radius of the window's top-left and top-right corners.
///
/// Whatever paints into a corner has to round it too: gpui clips children to a
/// rectangle, not to their parent's corners.
pub fn corners(window: &Window) -> (Pixels, Pixels) {
    let Some(tiling) = ours(window) else { return (px(0.), px(0.)) };
    // Inside the hairline border, so a pixel tighter than the border's own.
    let radius = |square: bool| px(if square { 0. } else { RADIUS - 1. });
    (radius(tiling.top || tiling.left), radius(tiling.top || tiling.right))
}

/// Draws the frame around a window's contents.
pub fn wrap(bar: TitleBar, content: impl IntoElement, window: &mut Window, cx: &App) -> AnyElement {
    let Some(tiling) = ours(window) else {
        // Once told of a margin, the desktop has to be told it has gone.
        if window.client_inset().is_some_and(|inset| inset > px(0.)) {
            window.set_client_inset(px(0.));
        }
        return content.into_any_element();
    };
    window.set_client_inset(px(MARGIN));

    let theme = cx.theme();
    let [top, right, bottom, left] = margins(tiling);
    let resizable = !matches!(bar, TitleBar::Fixed);
    let grips = if resizable { grips(window.viewport_size(), tiling) } else { Vec::new() };

    let strip = match bar {
        TitleBar::Toolbar => None,
        TitleBar::Titled(title) => Some(render_strip(title, true, theme, window)),
        TitleBar::Fixed => Some(render_strip(SharedString::default(), false, theme, window)),
    };

    div()
        .relative()
        .size_full()
        .pt(px(top))
        .pr(px(right))
        .pb(px(bottom))
        .pl(px(left))
        .children(grips.into_iter().map(|(area, edge)| {
            div()
                .absolute()
                .left(area.origin.x)
                .top(area.origin.y)
                .w(area.size.width)
                .h(area.size.height)
                .cursor(cursor(edge))
                .on_mouse_down(MouseButton::Left, move |_, window, _| window.start_window_resize(edge))
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .size_full()
                .overflow_hidden()
                .border_color(theme.border)
                .when(!tiling.top, |this| this.border_t_1())
                .when(!tiling.right, |this| this.border_r_1())
                .when(!tiling.bottom, |this| this.border_b_1())
                .when(!tiling.left, |this| this.border_l_1())
                .when(!tiling.top && !tiling.left, |this| this.rounded_tl(px(RADIUS)))
                .when(!tiling.top && !tiling.right, |this| this.rounded_tr(px(RADIUS)))
                .when(!tiling.is_tiled(), |this| {
                    this.shadow(vec![BoxShadow {
                        color: hsla(0., 0., 0., 0.35),
                        offset: point(px(0.), px(1.)),
                        // The blur reaches about twice its radius, and past
                        // the margin it would be cut off in a straight line.
                        blur_radius: px(MARGIN / 2.),
                        spread_radius: px(0.),
                    }])
                })
                .children(strip)
                .child(div().flex_1().min_h_0().child(content)),
        )
        .into_any_element()
}

/// The title bar of a window that has no toolbar to use as one.
fn render_strip(title: SharedString, resizable: bool, theme: &Theme, window: &Window) -> Stateful<Div> {
    let (left, right) = corners(window);
    let strip = div()
        .id("window-title")
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .h(px(HEADER_HEIGHT))
        .flex_shrink_0()
        // As much on the left as the buttons take on the right, so the title
        // is in the middle of the window and is cut before it reaches them.
        .px(px(96.))
        .rounded_tl(left)
        .rounded_tr(right)
        .bg(theme.panel)
        .border_b_1()
        .border_color(theme.border_subtle)
        .font_family(theme.font)
        .text_size(theme.small_text_size)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.text_muted)
        .child(div().min_w_0().truncate().child(title))
        .child(
            div()
                .absolute()
                .top_0()
                .right(px(10.))
                .h_full()
                .flex()
                .items_center()
                .child(buttons(resizable, theme, window)),
        );
    handle(strip, window)
}

/// The window buttons, for a toolbar that is the title bar. `None` where the
/// system draws its own.
pub fn controls(theme: &Theme, window: &Window) -> Option<Div> {
    ours(window).map(|_| buttons(true, theme, window))
}

fn buttons(resizable: bool, theme: &Theme, window: &Window) -> Div {
    // What this desktop can do. A button for something it cannot is one that
    // does nothing when pressed.
    let can = window.window_controls();
    let maximized = window.is_maximized();

    div()
        .flex()
        .items_center()
        .gap_1()
        .flex_shrink_0()
        .children((resizable && can.minimize).then(|| {
            button("window-minimize", icons::WINDOW_MINIMIZE, theme)
                .on_click(|_, window, _| window.minimize_window())
        }))
        .children((resizable && can.maximize).then(|| {
            let icon = if maximized { icons::WINDOW_RESTORE } else { icons::WINDOW_MAXIMIZE };
            button("window-maximize", icon, theme).on_click(|_, window, _| window.zoom_window())
        }))
        .child(
            button("window-close", icons::WINDOW_CLOSE, theme)
                // The same path as the shortcut, so a window that saves a
                // draft or its position on the way out does that here too.
                .on_click(|_, window, cx| window.dispatch_action(Box::new(CloseWindow), cx)),
        )
}

fn button(id: &'static str, icon: &'static str, theme: &Theme) -> Stateful<Div> {
    let (hover, text) = (theme.hover, theme.text);
    not_a_handle(
        div()
            .id(id)
            .group(id)
            .flex()
            .items_center()
            .justify_center()
            .size(px(24.))
            .flex_shrink_0()
            .rounded_full()
            .hover(move |s| s.bg(hover))
            .child(
                svg()
                    .path(icon)
                    .size(px(14.))
                    .text_color(theme.text_muted)
                    .group_hover(id, move |s| s.text_color(text)),
            ),
    )
}

/// Where the press on a title bar stands.
///
/// The press cannot start the move itself: the desktop takes the pointer for
/// the length of one, so the second half of a double click would never arrive.
/// The move starts when the pointer does.
#[derive(Clone, Copy, PartialEq)]
enum Press {
    None,
    /// Something in the bar has it: a button, or the search field.
    Taken,
    /// The bar has it, and it becomes a move if the pointer moves.
    Held,
}

thread_local! {
    /// One for the whole app, because there is one pointer.
    static PRESS: Cell<Press> = const { Cell::new(Press::None) };
}

/// Makes a bar the thing the window is moved by: drag to move it, double click
/// to maximise it, right click for the desktop's own window menu.
pub fn handle<E: InteractiveElement>(bar: E, window: &Window) -> E {
    if ours(window).is_none() {
        return bar;
    }
    bar.on_mouse_down(MouseButton::Left, |event: &MouseDownEvent, window, _| {
        if PRESS.replace(Press::None) == Press::Taken {
            return;
        }
        if event.click_count == 2 && window.window_controls().maximize {
            window.zoom_window();
        } else {
            PRESS.set(Press::Held);
        }
    })
    .on_mouse_move(|event: &MouseMoveEvent, window, _| {
        if PRESS.get() == Press::Held {
            PRESS.set(Press::None);
            if event.dragging() {
                window.start_window_move();
            }
        }
    })
    .on_mouse_up(MouseButton::Left, |_, _, _| PRESS.set(Press::None))
    .on_mouse_down(MouseButton::Right, |event: &MouseDownEvent, window, _| {
        if PRESS.replace(Press::None) != Press::Taken && window.window_controls().window_menu {
            window.show_window_menu(event.position);
        }
    })
}

/// Marks something in a title bar that is pressed for its own sake.
///
/// It says so rather than stopping the press, because the window still has to
/// hear it: a click on the toolbar is also what takes the keyboard back from
/// the search field.
pub fn not_a_handle<E: InteractiveElement>(element: E) -> E {
    element
        .on_mouse_down(MouseButton::Left, |_, _, _| PRESS.set(Press::Taken))
        .on_mouse_down(MouseButton::Right, |_, _, _| PRESS.set(Press::Taken))
}

fn cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

/// The places around a window it can be resized from, covering the margin with
/// no gaps and no overlaps.
///
/// A corner is an L of two pieces rather than a square, so that it reaches
/// further along each side than the margin is wide.
fn grips(outer: Size<Pixels>, tiling: Tiling) -> Vec<(Bounds<Pixels>, ResizeEdge)> {
    let (width, height) = (f32::from(outer.width), f32::from(outer.height));
    let [top, right, bottom, left] = margins(tiling);
    let mut grips = Vec::new();
    let mut add = |x: f32, y: f32, w: f32, h: f32, edge| {
        if w > 0. && h > 0. {
            grips.push((Bounds::new(point(px(x), px(y)), size(px(w), px(h))), edge));
        }
    };

    // A corner needs both of its sides free. With one of them tiled, the other
    // runs the whole way along.
    let corner = |a: f32, b: f32| if a > 0. && b > 0. { CORNER_GRIP } else { 0. };
    let (tl, tr) = (corner(top, left), corner(top, right));
    let (bl, br) = (corner(bottom, left), corner(bottom, right));

    add(tl, 0., width - tl - tr, top, ResizeEdge::Top);
    add(bl, height - bottom, width - bl - br, bottom, ResizeEdge::Bottom);
    add(0., tl, left, height - tl - bl, ResizeEdge::Left);
    add(width - right, tr, right, height - tr - br, ResizeEdge::Right);

    add(0., 0., tl, top, ResizeEdge::TopLeft);
    add(0., top, left, tl - top, ResizeEdge::TopLeft);
    add(width - tr, 0., tr, top, ResizeEdge::TopRight);
    add(width - right, top, right, tr - top, ResizeEdge::TopRight);
    add(0., height - bottom, bl, bottom, ResizeEdge::BottomLeft);
    add(0., height - bl, left, bl - bottom, ResizeEdge::BottomLeft);
    add(width - br, height - bottom, br, bottom, ResizeEdge::BottomRight);
    add(width - right, height - br, right, br - bottom, ResizeEdge::BottomRight);

    grips
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTER: (f32, f32) = (400., 300.);

    /// Every grip under a point, sampled at the middle of a pixel.
    fn under(tiling: Tiling, x: f32, y: f32) -> Vec<ResizeEdge> {
        grips(size(px(OUTER.0), px(OUTER.1)), tiling)
            .into_iter()
            .filter(|(area, _)| area.contains(&point(px(x + 0.5), px(y + 0.5))))
            .map(|(_, edge)| edge)
            .collect()
    }

    #[test]
    fn the_whole_margin_resizes_and_nothing_inside_it_does() {
        // A gap is a stretch of border that does nothing; an overlap asks the
        // desktop for two resizes at once; a grip inside the window takes the
        // click from whatever is drawn there.
        let tilings = [
            Tiling::default(),
            Tiling { left: true, ..Default::default() },
            Tiling { top: true, right: true, ..Default::default() },
            Tiling { top: true, bottom: true, left: true, right: false },
            Tiling::tiled(),
        ];
        for tiling in tilings {
            let [top, right, bottom, left] = margins(tiling);
            for x in 0..OUTER.0 as i32 {
                for y in 0..OUTER.1 as i32 {
                    let (x, y) = (x as f32, y as f32);
                    let margin =
                        x < left || y < top || x >= OUTER.0 - right || y >= OUTER.1 - bottom;
                    assert_eq!(
                        under(tiling, x, y).len(),
                        usize::from(margin),
                        "at {x},{y} with {tiling:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn each_part_of_the_border_pulls_its_own_way() {
        let at = |x, y| under(Tiling::default(), x, y);
        assert_eq!(at(200., 3.), [ResizeEdge::Top]);
        assert_eq!(at(200., 296.), [ResizeEdge::Bottom]);
        assert_eq!(at(3., 150.), [ResizeEdge::Left]);
        assert_eq!(at(396., 150.), [ResizeEdge::Right]);
        assert_eq!(at(3., 3.), [ResizeEdge::TopLeft]);
        assert_eq!(at(396., 3.), [ResizeEdge::TopRight]);
        assert_eq!(at(3., 296.), [ResizeEdge::BottomLeft]);
        assert_eq!(at(396., 296.), [ResizeEdge::BottomRight]);
        // Along the side, past where a square corner would have ended.
        assert_eq!(at(3., 15.), [ResizeEdge::TopLeft]);
        assert_eq!(at(384., 296.), [ResizeEdge::BottomRight]);
    }

    #[test]
    fn a_window_against_the_edge_of_the_screen_has_no_corner_there() {
        let left = Tiling { left: true, ..Default::default() };
        assert_eq!(under(left, 3., 3.), [ResizeEdge::Top]);
        assert_eq!(under(left, 3., 150.), []);
        assert_eq!(under(left, 396., 3.), [ResizeEdge::TopRight]);
    }
}
