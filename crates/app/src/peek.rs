//! A look at an attached picture, while the pointer rests on its name.
//!
//! Only at pictures that are already here: with the message when it was synced,
//! or in the draft being written. One that is still on the server is not
//! fetched for this, since moving the pointer is not asking for a download.
//!
//! It lets go of the picture as soon as the pointer leaves.
//!
//! And the picture itself, large and in the window, once it is pressed: see
//! [`Viewer`].

use std::sync::Arc;
use std::time::Duration;

use crate::ui::prelude::*;
use crate::ui::{AnyElement, Context, Picture, Position, SharedString, Task, Window, div, img, px};
use peakmail_core::MessageId;

use crate::{
    compose::Composer,
    i18n::tr,
    images,
    popup::{self, ButtonKind},
    theme::Theme,
    workspace::Workspace,
};

/// How long the pointer rests first. Crossing a row of names on the way to
/// something else opens nothing.
const REST: Duration = Duration::from_millis(180);

/// The most room a picture is given.
const ROOM: (f32, f32) = (360., 280.);
/// The least, so that the name under an icon can be read.
const LEAST: f32 = 160.;
/// Between the pointer and the card. Under the pointer it would take the
/// pointer off the name, which closes it.
const APART: f32 = 18.;
/// The card's own padding on two sides, and the lines under the picture.
const EDGE: f32 = 18.;
const WORDS: f32 = 44.;

/// More pixels than this are not decoded for a glance: a small file can claim
/// to be a picture that fills the memory.
const MOST_PIXELS: u64 = 80_000_000;

/// What the viewer keeps clear around a picture: the window's edge, and the
/// sheet's own padding, name and buttons.
const VIEWER_ROOM: (f32, f32) = (120., 190.);
/// The narrowest the viewer gets, so that its name and buttons fit.
const VIEWER_LEAST: f32 = 420.;

/// Whose file it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Of {
    Message(MessageId, usize),
    Draft(usize),
}

/// A picture being looked at.
struct Shown {
    picture: Arc<Picture>,
    pixels: (u32, u32),
    name: SharedString,
    bytes: usize,
}

/// A picture of the open message, shown over the window.
///
/// Here rather than in another program, for the reason a file is saved and not
/// opened: what an attachment says it is does not get to pick what runs.
pub(crate) struct Viewer {
    message: MessageId,
    index: usize,
    shown: Shown,
}

impl Viewer {
    /// `None` when the bytes are not a picture that can be drawn.
    pub(crate) fn open(message: MessageId, index: usize, mime: &str, name: String, bytes: Vec<u8>) -> Option<Self> {
        Some(Self { message, index, shown: open(mime, name, bytes)? })
    }

    pub(crate) fn message(&self) -> MessageId {
        self.message
    }
}

/// What the pointer rests on, and the picture once it is ready.
#[derive(Default)]
pub(crate) struct Peek {
    of: Option<Of>,
    at: Position,
    shown: Option<Shown>,
    /// Dropped when the pointer leaves, which stops it.
    loading: Option<Task<()>>,
}

/// Whether a file is worth opening to see if it is a picture. Senders label
/// them wrongly often enough that the name counts too.
pub(crate) fn may_be_picture(mime: &str, name: &str) -> bool {
    let named = name.rsplit_once('.').is_some_and(|(_, ending)| {
        ["png", "jpg", "jpeg", "gif", "webp", "bmp"].iter().any(|e| ending.eq_ignore_ascii_case(e))
    });
    named || (mime.to_ascii_lowercase().starts_with("image/") && !mime.to_ascii_lowercase().contains("svg"))
}

fn open(mime: &str, name: String, bytes: Vec<u8>) -> Option<Shown> {
    let size = bytes.len();
    let pixels = images::dimensions(&bytes)?;
    if u64::from(pixels.0) * u64::from(pixels.1) > MOST_PIXELS {
        return None;
    }
    let picture = images::decode(mime, &bytes)?;
    Some(Shown { picture, pixels, name: name.into(), bytes: size })
}

/// The size a picture is shown at: whole, and never larger than it is.
fn fit((width, height): (u32, u32), room: (f32, f32)) -> (f32, f32) {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (room.0 / width).min(room.1 / height).min(1.);
    ((width * scale).max(1.), (height * scale).max(1.))
}

/// Where the card goes: below the pointer, or above it where there is no room,
/// and inside the window.
fn place(at: Position, (width, height): (f32, f32), window: (f32, f32)) -> (f32, f32) {
    let left = at.x.0.min(window.0 - width - 8.).max(8.);
    let below = at.y.0 + APART;
    let top = match below + height > window.1 {
        true => (at.y.0 - APART - height).max(8.),
        false => below,
    };
    (left, top)
}

impl Shown {
    /// Its size in pixels, and in bytes.
    fn about(&self) -> SharedString {
        format!(
            "{} \u{00D7} {}  \u{00B7}  {}",
            self.pixels.0,
            self.pixels.1,
            peakmail_core::format_size(self.bytes.min(u32::MAX as usize) as u32),
        )
        .into()
    }
}

/// The size the viewer draws a picture at. Whole, but for one far taller than
/// it is wide, a screenshot of a page mostly: whole it would be too small to
/// read, so it is as wide as there is room for and scrolls.
fn view((width, height): (u32, u32), room: (f32, f32)) -> (f32, f32) {
    let tall = height > width.saturating_mul(2);
    fit((width, height), if tall { (room.0, f32::MAX) } else { room })
}

/// The window's size.
fn window_size() -> (f32, f32) {
    Window::drawing()
        .window_bounds()
        .map_or((f32::MAX, f32::MAX), |(.., width, height, _)| (width, height))
}

impl Peek {
    /// Forgets the picture. `true` when there was one on screen.
    pub(crate) fn close(&mut self) -> bool {
        self.of = None;
        self.loading = None;
        self.shown.take().is_some()
    }

    pub(crate) fn of(&self) -> Option<Of> {
        self.of
    }

    pub(crate) fn render(&self, theme: &Theme) -> Option<AnyElement> {
        let shown = self.shown.as_ref()?;
        let (width, height) = fit(shown.pixels, ROOM);
        let card = (width.max(LEAST) + EDGE, height + EDGE + WORDS);
        let (left, top) = place(self.at, card, window_size());
        Some(
            popup::menu("picture-peek", theme)
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(card.0))
                .p_2()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .justify_center()
                        .child(img(shown.picture.source()).w(px(width)).h(px(height))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().truncate().child(shown.name.clone()))
                        .child(
                            div()
                                .text_size(theme.small_text_size)
                                .text_color(theme.text_faint)
                                .child(shown.about()),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Workspace {
    /// The picture being looked at, large. A press beside it or Escape closes it.
    pub(crate) fn render_viewer(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Viewer { message, index, shown } = self.viewer.as_ref()?;
        let (message, index, name) = (*message, *index, shown.name.to_string());
        let window = window_size();
        let room = ((window.0 - VIEWER_ROOM.0).max(1.), (window.1 - VIEWER_ROOM.1).max(1.));
        let (width, height) = view(shown.pixels, room);
        Some(
            popup::scrim("viewer-scrim", theme)
                .justify_center()
                .on_click(cx.listener(|this, _, _, cx| this.close_viewer(cx)))
                .child(
                    popup::sheet("viewer", theme)
                        .w(px(width.max(VIEWER_LEAST) + 34.))
                        .p_4()
                        .gap_3()
                        .child(
                            div()
                                .id("viewer-picture")
                                .max_h(px(room.1))
                                .overflow_y_scroll()
                                .child(
                                    div().flex().justify_center().child(
                                        img(shown.picture.source())
                                            .w(px(width))
                                            .h(px(height))
                                            .flex_shrink_0(),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(div().truncate().text_color(theme.text).child(shown.name.clone()))
                                        .child(
                                            div()
                                                .text_size(theme.small_text_size)
                                                .text_color(theme.text_faint)
                                                .truncate()
                                                .child(shown.about()),
                                        ),
                                )
                                .child(
                                    popup::button("viewer-close", theme, ButtonKind::Secondary)
                                        .tooltip("Esc")
                                        .on_click(cx.listener(|this, _, _, cx| this.close_viewer(cx)))
                                        .child(tr("Close")),
                                )
                                .child(
                                    popup::button("viewer-save", theme, ButtonKind::Primary)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.close_viewer(cx);
                                            this.save_attachment(message, index, name.clone(), cx);
                                        }))
                                        .child(tr("Save to Downloads")),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn close_viewer(&mut self, cx: &mut Context<Self>) {
        if self.viewer.take().is_some() {
            cx.notify_panes(crate::ui::panes::OVERLAY);
        }
    }

    /// The pointer came to rest on an attachment of the open message at `at`,
    /// or left it.
    pub(crate) fn peek_attachment(
        &mut self,
        message: MessageId,
        index: usize,
        file: (String, String),
        at: Option<Position>,
        cx: &mut Context<Self>,
    ) {
        let of = Of::Message(message, index);
        let Some(at) = at else {
            if self.peek.of() == Some(of) && self.peek.close() {
                cx.notify_panes(crate::ui::panes::OVERLAY);
            }
            return;
        };
        self.peek.close();
        self.peek.of = Some(of);
        self.peek.at = at;
        let store = self.store.clone();
        self.peek.loading = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let (mime, name) = file;
            let shown = cx
                .background_executor()
                .spawn(async move {
                    let bytes = store.attachment_bytes(message, index).ok()??;
                    open(&mime, name, bytes)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.peek.of() == Some(of) && shown.is_some() {
                    this.peek.shown = shown;
                    cx.notify_panes(crate::ui::panes::OVERLAY);
                }
            })
            .ok();
        }));
    }
}

impl Composer {
    /// The same for a file on the draft.
    pub(crate) fn peek_file(&mut self, index: usize, at: Option<Position>, cx: &mut Context<Self>) {
        let of = Of::Draft(index);
        let Some(at) = at else {
            if self.peek.of() == Some(of) && self.peek.close() {
                cx.notify();
            }
            return;
        };
        self.peek.close();
        self.peek.of = Some(of);
        self.peek.at = at;
        self.peek.loading = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let Ok(Some((mime, name, bytes))) =
                this.update(cx, |this, _| (this.peek.of() == Some(of)).then(|| this.file(index)).flatten())
            else {
                return;
            };
            let shown =
                cx.background_executor().spawn(async move { open(&mime, name, bytes) }).await;
            this.update(cx, |this, cx| {
                if this.peek.of() == Some(of) && shown.is_some() {
                    this.peek.shown = shown;
                    cx.notify();
                }
            })
            .ok();
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_shown_whole_and_never_enlarged() {
        assert_eq!(fit((16, 16), ROOM), (16., 16.));
        assert_eq!(fit((3600, 1400), ROOM), (360., 140.));
        assert_eq!(fit((1000, 2800), ROOM), (100., 280.));
        // A long screenshot is as wide as it can be, to be read, and scrolls.
        assert_eq!(view((1244, 2753), (1160., 700.)), (1160., 2753. * (1160. / 1244.)));
        assert_eq!(view((3000, 4000), (1160., 700.)), (525., 700.));
        // One pixel high is still a pixel.
        assert_eq!(fit((36_000, 1), ROOM), (360., 1.));
    }

    #[test]
    fn the_card_stays_in_the_window_and_off_the_pointer() {
        let at = |x: f32, y: f32| Position { x: px(x), y: px(y) };
        let window = (1000., 700.);
        assert_eq!(place(at(100., 100.), (300., 200.), window), (100., 118.));
        // By the right edge it moves left, by the bottom one it goes above.
        assert_eq!(place(at(950., 650.), (300., 200.), window), (692., 432.));
    }

    #[test]
    fn only_pictures_are_opened() {
        assert!(may_be_picture("image/png", "a"));
        assert!(may_be_picture("application/octet-stream", "Photo.JPG"));
        assert!(!may_be_picture("application/pdf", "report.pdf"));
        // A document with scripts and links of its own, not a picture.
        assert!(!may_be_picture("image/svg+xml", "logo.svg"));
        assert!(open("image/png", "a.png".into(), b"not a picture".to_vec()).is_none());
    }
}
