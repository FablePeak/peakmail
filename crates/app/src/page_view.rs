//! Draws a letter as its sender laid it out, out of the window's own views.
//!
//! [`peakmail_core::page`] has worked out the boxes; each becomes one native
//! view, so a newsletter scrolls, is selected and is drawn like the rest of
//! the window, with no browser in it.

use nsh_core::color::Hsla;
use nsh_core::element::{
    self, AnyElement, Interactive as _, IntoElement as _, ParentElement as _, SharedString, Styled as _,
    View,
};
use nsh_core::geometry::{px, relative};
use peakmail_core::html::{ImageSource, Rgba};
use peakmail_core::page::{
    self, Align, Block, Border, Family, Frame, Grid, Length, Line, Node, Page, Place, Run, Sides, Text, Track,
};

use crate::i18n::tr;
use crate::images::{Embedded, Remote};
use crate::message_view::BlockImages;
use crate::theme::{self, Theme};
use crate::ui::{FontWeight, tooltip_box};

/// Text its sender gave no colour, on white: Gmail's.
const INK: Rgba = Rgba { r: 0x22, g: 0x22, b: 0x22, a: 255 };
const WHITE: Rgba = Rgba { r: 255, g: 255, b: 255, a: 255 };

/// Room for a list's mark, before the words.
const MARKER: f32 = 24.;

/// What is behind something: the colour the sender had there, and the one it
/// is drawn in. In a dark theme white paper is the theme's own background, and
/// words have to be told from that and not from white.
#[derive(Debug, Clone, Copy)]
struct Ground {
    sent: Hsla,
    drawn: Hsla,
    /// The sender's own colour is there: a button's, a banner's, a photo's.
    /// What they put on it was chosen for it.
    kept: bool,
    /// It is a picture, of which nobody here knows the colours.
    photo: bool,
}

/// How much colour there is in one, from none in a grey to 1.
fn chroma(color: Hsla) -> f32 {
    let c = nsh_core::color::Rgba::from(color);
    c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b)
}

/// The sender's paper colours turned over for a dark theme: white is the
/// theme's background, a light grey a little lighter than that, and a pale
/// blue a deep one. None for one that is itself in the dark: a button, a
/// banner, or anything dark already.
fn turned(color: Hsla, theme: &Theme) -> Option<Hsla> {
    let pale = color.l >= 0.8 || color.l >= 0.5 && chroma(color) < 0.25;
    if !pale {
        return None;
    }
    let night = theme.background;
    let l = night.l + (1. - color.l) * (0.95 - night.l);
    Some(if chroma(color) < 0.03 {
        Hsla { l, a: 1., ..night }
    } else {
        Hsla { h: color.h, s: color.s * 0.45, l: l.max(night.l + 0.03), a: 1. }
    })
}

/// The colours a letter is drawn in.
struct Palette<'a> {
    theme: &'a Theme,
    /// The letter was designed, for white paper; otherwise it is words, and in
    /// the window's own colours.
    paper: bool,
}

/// What the whole letter is drawn with.
struct Sheet<'a> {
    palette: Palette<'a>,
    images: &'a BlockImages<'a>,
}

impl<'a> std::ops::Deref for Sheet<'a> {
    type Target = Palette<'a>;

    fn deref(&self) -> &Palette<'a> {
        &self.palette
    }
}

/// The letter, as wide as it is given room for.
pub(crate) fn render(page: &Page, theme: &Theme, images: &BlockImages<'_>) -> AnyElement {
    let sheet = Sheet { palette: Palette { theme, paper: page.designed }, images };
    let mut body = element::view().w_full().min_w(px(0.)).flex_col();
    let mut on = sheet.paper();
    if page.designed {
        if let Some(color) = page.background {
            on = sheet.ground(color, on);
        }
        body = padded(body.bg(on.drawn), page.margin);
    }
    body.children(sheet.nodes(&page.nodes, on)).into_element()
}

fn solid(color: Rgba) -> Hsla {
    nsh_core::color::Rgba {
        r: f32::from(color.r) / 255.,
        g: f32::from(color.g) / 255.,
        b: f32::from(color.b) / 255.,
        a: f32::from(color.a) / 255.,
    }
    .into()
}

fn family(family: Family) -> &'static str {
    match family {
        Family::Sans => "Arial",
        Family::Serif => "Times New Roman",
        Family::Mono => "Courier New",
        Family::Georgia => "Georgia",
        Family::Verdana => "Verdana",
        Family::Tahoma => "Tahoma",
        Family::Trebuchet => "Trebuchet MS",
        Family::Segoe => "Segoe UI",
        Family::Calibri => "Calibri",
        Family::Consolas => "Consolas",
    }
}

fn weight(weight: u16) -> FontWeight {
    FontWeight(weight)
}

fn spaced(mut view: View, margin: Sides) -> View {
    if margin.top != 0. {
        view = view.mt(px(margin.top));
    }
    if margin.right != 0. {
        view = view.mr(px(margin.right));
    }
    if margin.bottom != 0. {
        view = view.mb(px(margin.bottom));
    }
    if margin.left != 0. {
        view = view.ml(px(margin.left));
    }
    view
}

fn padded(mut view: View, padding: Sides) -> View {
    if padding.top > 0. {
        view = view.pt(px(padding.top));
    }
    if padding.right > 0. {
        view = view.pr(px(padding.right));
    }
    if padding.bottom > 0. {
        view = view.pb(px(padding.bottom));
    }
    if padding.left > 0. {
        view = view.pl(px(padding.left));
    }
    view
}

fn placed(view: View, place: Place) -> View {
    match place {
        Place::Fill => view,
        Place::Start => view.self_start(),
        Place::Center => view.self_center(),
        Place::End => view.self_end(),
    }
}

/// The widest a box may insist on being. One that asks for more gives way where
/// the pane is narrower, rather than being cut off at both sides.
const INSISTS: f32 = 240.;

fn at_least(view: View, width: Length) -> View {
    match width {
        Length::Auto => view,
        Length::Px(w) if w > INSISTS => view.min_w(px(0.)),
        Length::Px(w) => view.min_w(px(w)),
        Length::Percent(p) => view.min_w(relative((p / 100.).min(1.))),
    }
}

/// What a box says of its width, of which only one can hold where the pane is
/// narrower than either: a width is never more than there is room for.
fn given(width: Length, most: Length) -> (Length, Length) {
    match (width, most) {
        (Length::Px(w), Length::Px(limit)) => (Length::Px(w.min(limit)), Length::Auto),
        other => other,
    }
}

fn wide(view: View, width: Length, most: Length) -> View {
    let (width, most) = given(width, most);
    let view = match width {
        Length::Auto => view,
        Length::Px(w) => view.w(px(w)),
        Length::Percent(p) => view.w(relative((p / 100.).min(1.))),
    };
    match most {
        // As wide as there is room for, up to so much.
        Length::Px(w) => view.max_w(px(w)),
        Length::Percent(p) => view.max_w(relative((p / 100.).min(1.))),
        Length::Auto => view.max_w_full(),
    }
}

impl Palette<'_> {
    /// What a letter that says nothing of it is on: white, as the sender saw
    /// it.
    fn paper(&self) -> Ground {
        let white = solid(WHITE);
        let own = !self.paper || !self.theme.is_light;
        Ground { sent: white, drawn: if own { self.theme.background } else { white }, kept: false, photo: false }
    }

    /// `color` over what is behind it.
    fn ground(&self, color: Rgba, on: Ground) -> Ground {
        let sent = theme::fill(color, on.sent);
        if self.theme.is_light {
            return Ground { sent, drawn: theme::fill(color, on.drawn), kept: self.paper, photo: false };
        }
        match turned(sent, self.theme) {
            Some(drawn) => Ground { sent, drawn, kept: false, photo: false },
            None => Ground { sent, drawn: sent, kept: true, photo: false },
        }
    }

    /// The sender's colour for words or a line, so that it stands out from
    /// what is behind it as it did for them. `least` is the contrast it has
    /// to have.
    fn on(&self, color: Rgba, on: Ground, least: f32) -> Hsla {
        let own = theme::fill(color, on.sent);
        if self.theme.is_light {
            return if self.paper { solid(color) } else { theme::readable(color, on.drawn) };
        }
        if on.kept {
            // Theirs on theirs, unless it is meant for paper that is not
            // there: words no picture came to be behind.
            return if on.photo || theme::contrast(own, on.drawn) >= 1.5 {
                solid(color)
            } else {
                theme::apart(own, on.drawn, 2.2)
            };
        }
        if theme::contrast(own, on.sent) < 1.15 {
            // Not to be seen by the sender's readers either.
            return on.drawn;
        }
        let turned = if chroma(own) < 0.25 || own.l < 0.2 {
            Hsla { l: 0.96 - 0.62 * own.l, s: own.s * 0.5, ..own }
        } else {
            own
        };
        theme::apart(turned, on.drawn, least.min(theme::contrast(own, on.sent)))
    }

    /// A button on what is behind it. A black one, on white that is no longer
    /// white, is made light enough to be seen.
    fn button(&self, mut fill: Ground, around: Ground) -> Ground {
        // On its own colour, a cell's as wide as it, it is no button of its own.
        let same = around.kept && fill.sent == around.sent;
        if fill.kept && !same && !self.theme.is_light && theme::contrast(fill.drawn, around.drawn) < 1.6 {
            fill.drawn = Hsla { l: around.drawn.l + 0.16, s: fill.drawn.s * 0.5, ..fill.drawn };
        }
        fill
    }

    /// A line of the sender's: faint where theirs was.
    fn rule(&self, color: Rgba, on: Ground) -> Hsla {
        if color.a == 0 {
            return Hsla { a: 0., ..solid(color) };
        }
        if !self.paper {
            return self.theme.border;
        }
        if self.theme.is_light || on.kept {
            return solid(color);
        }
        let own = theme::fill(color, on.sent);
        if chroma(own) >= 0.25 {
            return self.on(color, on, 1.5);
        }
        let night = self.theme.background;
        let l = (night.l + (1. - own.l) * (0.95 - night.l)).min(0.62).max(on.drawn.l + 0.07);
        Hsla { l, a: 1., ..night }
    }

    /// A fill of the sender's, where one is wanted: white behind words shown
    /// in the window's own colours would be a hole in it.
    fn fill(&self, color: Rgba, on: Ground) -> Option<Ground> {
        let white = color.r >= 250 && color.g >= 250 && color.b >= 250;
        (self.paper || !white).then(|| self.ground(color, on))
    }

    fn ink(&self, run: &Run, on: Ground) -> Hsla {
        let behind = run.background.and_then(|c| self.fill(c, on));
        let on = behind.unwrap_or(on);
        let own = !self.paper || !self.theme.is_light;
        match run.color {
            Some(page::LINK) if run.link.is_some() && !self.paper && !on.kept => self.theme.link,
            Some(color) if behind.is_some() && !self.paper && self.theme.is_light => {
                theme::readable_on_fill(color, on.drawn)
            }
            Some(color) => self.on(color, on, 4.5),
            None if !own => solid(INK),
            None if on.kept || behind.is_some() => theme::on_fill(on.drawn),
            None => self.theme.text,
        }
    }
}

impl Sheet<'_> {
    fn nodes(&self, nodes: &[Node], on: Ground) -> Vec<AnyElement> {
        nodes.iter().filter_map(|node| self.node(node, on)).collect()
    }

    fn node(&self, node: &Node, on: Ground) -> Option<AnyElement> {
        Some(match node {
            Node::Box(block) => self.block(block, element::view(), on).into_element(),
            Node::Text(text) => self.text(text, on),
            Node::Image(picture) => return self.picture(picture, on),
            Node::Line(line) => self.line(line, on),
            Node::Grid(grid) => self.grid(grid, on),
        })
    }

    /// The view of a box, and what what is in it is on.
    fn frame(&self, mut view: View, frame: &Frame, on: Ground) -> (View, Ground) {
        let around = on;
        let mut on = on;
        view = padded(spaced(view, frame.margin), frame.padding);
        view = at_least(wide(placed(view, frame.place), frame.width, frame.max_width), frame.min_width);
        if frame.min_height > 0. {
            view = view.min_h(px(frame.min_height));
        }
        if let Some(fill) = frame.background.and_then(|c| self.fill(c, on)) {
            on = fill;
            if frame.link.is_some() {
                on = self.button(on, around);
            }
            view = view.bg(on.drawn);
        }
        if let Some((angle, from, to)) = frame.gradient {
            let mut ends = [self.ground(from, on), self.ground(to, on)];
            if frame.link.is_some() {
                ends = ends.map(|end| self.button(end, around));
            }
            let [from, to] = ends;
            view = view
                .bg_linear(nsh_core::geometry::deg(angle))
                .gradient_from(from.drawn)
                .gradient_to(to.drawn);
            on = if to.kept { to } else { from };
        }
        if frame.picture.as_ref().is_some_and(|source| self.ready(source).is_some()) {
            (on.kept, on.photo) = (true, true);
        }
        if frame.radius > 0. {
            view = view.rounded(px(frame.radius)).overflow_hidden();
        }
        if frame.borders.iter().any(Option::is_some) {
            // One in the fill's own colour is part of the fill.
            let of_fill = |b: &Border| {
                let fill = frame.background.or(frame.gradient.map(|(_, from, _)| from))?;
                if fill == b.color || on.kept && theme::contrast(solid(b.color), on.sent) < 1.3 {
                    return Some(on.drawn);
                }
                // Around a button it was chosen for the button.
                (on.kept && b.color.a == 255).then(|| solid(b.color))
            };
            view = self.bordered(view, &frame.borders, around, &of_fill);
        }
        if let Some(url) = &frame.link {
            view = opens(view, url);
        }
        (view, on)
    }

    fn bordered(&self, mut view: View, borders: &[Option<Border>; 4], on: Ground, of_fill: &dyn Fn(&Border) -> Option<Hsla>) -> View {
        let color = |b: &Border| of_fill(b).unwrap_or_else(|| self.rule(b.color, on));
        if let [Some(a), Some(b), Some(c), Some(d)] = borders
            && a == b && b == c && c == d
        {
            view = view.border(px(a.width)).border_color(color(a));
        } else {
            let [top, right, bottom, left] = borders;
            if let Some(b) = top {
                view = view.border_t(px(b.width)).border_t_color(color(b));
            }
            if let Some(b) = right {
                view = view.border_r(px(b.width)).border_r_color(color(b));
            }
            if let Some(b) = bottom {
                view = view.border_b(px(b.width)).border_b_color(color(b));
            }
            if let Some(b) = left {
                view = view.border_l(px(b.width)).border_l_color(color(b));
            }
        }
        if borders.iter().flatten().any(|b| b.dashed) { view.border_dashed() } else { view.border_solid() }
    }

    fn block(&self, block: &Block, view: View, on: Ground) -> View {
        let (mut view, on) = self.frame(view.flex_col().min_w(px(0.)), &block.frame, on);
        view = match block.down {
            Align::Start => view,
            Align::Center => view.justify_center(),
            Align::End => view.justify_end(),
        };
        if let Some(picture) = block.frame.picture.as_ref().and_then(|source| self.ready(source)) {
            view = view.relative().overflow_hidden().child(
                element::image(picture.source())
                    .object_fit(nsh_core::ResizeMode::Cover)
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .size_full(),
            );
        }
        // What it would have been at least, for a parent that is as wide as
        // what is in it.
        if let (Length::Auto, Length::Px(w)) = (block.frame.width, block.frame.min_width)
            && w > INSISTS
        {
            view = view.child(element::view().w(px(w)).max_w_full());
        }
        if let Some((mark, look)) = &block.marker {
            let size = look.size.unwrap_or(self.size());
            let line = block.children.first().and_then(|n| match n {
                Node::Text(text) => Some(text.line_height),
                _ => None,
            });
            let mut mark = element::text(SharedString::from(mark.clone()));
            if let Some(family) = self.family(look) {
                mark = mark.font_family(family);
            }
            view = view.relative().child(
                mark.absolute()
                    .top(px(block.frame.padding.top))
                    .left(px(-MARKER))
                    .w(px(MARKER - 6.))
                    .text_right()
                    .text_size(px(size))
                    .line_height(px(line.unwrap_or(size * 1.5)))
                    .text_color(self.ink(look, on)),
            );
        }
        view.children(self.nodes(&block.children, on))
    }

    fn line(&self, line: &Line, on: Ground) -> AnyElement {
        let mut row = element::view().flex_row().w_full().min_w(px(0.));
        if line.wrap {
            row = row.flex_wrap();
        }
        if line.gap > 0. {
            row = row.gap(px(line.gap));
        }
        row = match (line.apart, line.align) {
            (true, _) => row.justify_between(),
            (_, Align::Start) => row.justify_start(),
            (_, Align::Center) => row.justify_center(),
            (_, Align::End) => row.justify_end(),
        };
        row = match line.down {
            Align::Start => row.items_start(),
            Align::Center => row.items_center(),
            Align::End => row.items_end(),
        };
        for item in &line.items {
            let child = match item {
                // What is beside a floating picture has the rest of the line.
                Node::Box(block) if block.frame.place == Place::Fill && block.frame.width == Length::Auto => {
                    self.block(block, element::view().flex_1(), on).into_element()
                }
                Node::Text(text) => {
                    element::view().flex_shrink(1.).min_w(px(0.)).max_w_full().child(self.text(text, on)).into_element()
                }
                other => match self.node(other, on) {
                    Some(child) => child,
                    None => continue,
                },
            };
            row = row.child(child);
        }
        row.into_element()
    }

    fn grid(&self, grid: &Grid, on: Ground) -> AnyElement {
        let spanned = |at: usize| {
            grid.cells.iter().any(|c| c.columns > 1 && (c.column..c.column + c.columns).contains(&(at as u16)))
        };
        let tracks: Vec<String> = grid
            .columns
            .iter()
            .enumerate()
            .map(|(at, track)| match track {
                Track::Auto => "auto".to_string(),
                // A wide one gives way where the pane is narrow.
                Track::Px(w) if *w > INSISTS => format!("minmax(0px, {w}px)"),
                Track::Px(w) => format!("{w}px"),
                // Hardly any: as narrow as its words let it be, though not
                // those of a cell that goes over others too.
                Track::Percent(p) if *p < 20. && !(*p > 2. && spanned(at)) => format!("minmax(min-content, {p}%)"),
                Track::Percent(p) => format!("{p}%"),
                Track::Rest => "1fr".to_string(),
                Track::Share(n) => format!("minmax(0px, {n}fr)"),
            })
            .collect();
        let (view, on) = self.frame(element::view(), &grid.frame, on);
        let mut view = view
            .grid()
            .min_w(px(0.))
            .grid_template_columns(SharedString::from(tracks.join(" ")));
        view = view.gap_x(px(grid.gap)).gap_y(px(grid.down));
        let columns = grid.columns.len() as u16;
        view.children(grid.cells.iter().map(|cell| {
            let mut holder = element::view()
                .col_start(cell.column as i16 + 1)
                .row_start(cell.row as i16 + 1);
            let across = cell.columns.min(columns.saturating_sub(cell.column)).max(1);
            if across > 1 {
                holder = holder.col_end((cell.column + across) as i16 + 1);
            }
            if cell.rows > 1 {
                holder = holder.row_end((cell.row + cell.rows) as i16 + 1);
            }
            self.block(&cell.block, holder, on).into_element()
        }))
        .into_element()
    }

    fn size(&self) -> f32 {
        if self.paper { page::TEXT_SIZE } else { self.theme.text_size.0 }
    }

    /// None for the window's own face, which a letter with no look of its own
    /// is in.
    fn family(&self, run: &Run) -> Option<&'static str> {
        match run.family {
            Some(Family::Mono | Family::Consolas) if !self.paper => Some(self.theme.mono_font),
            _ if !self.paper => None,
            Some(own) => Some(family(own)),
            None => Some(family(Family::Sans)),
        }
    }

    fn text(&self, text: &Text, on: Ground) -> AnyElement {
        let base = self.size();
        // Where the letter set no height, the window's text needs its own.
        let line = if self.paper { text.line_height } else { text.line_height.max(base * 1.45) };
        let mut block = element::text(SharedString::default()).line_height(px(line));
        block = match text.align {
            Align::Start => block,
            Align::Center => block.text_center(),
            Align::End => block.text_right(),
        };
        if text.no_wrap {
            block = block.whitespace_nowrap();
        }
        // What most of it shares goes on the text itself.
        let one = text.runs.len() == 1 && text.runs[0].picture.is_none() && text.runs[0].link.is_none();
        for run in &text.runs {
            if let Some(picture) = &run.picture {
                if let Some(picture) = self.picture(picture, on) {
                    block = block.child(picture);
                }
                continue;
            }
            if one {
                block = block.child(SharedString::from(run.text.clone()));
                block = self.look(block, run, base, on);
                continue;
            }
            let mut piece = self.look(element::text(SharedString::from(run.text.clone())), run, base, on);
            if let Some(url) = &run.link {
                let url = url.clone();
                piece = piece
                    .cursor_pointer()
                    .on_press(move |_: &element::PressEvent| crate::links::open(&url));
            }
            block = block.child(piece);
        }
        block.into_element()
    }

    fn look(&self, mut text: element::Text, run: &Run, base: f32, on: Ground) -> element::Text {
        text = text
            .text_size(px(run.size.unwrap_or(base)))
            .text_color(self.ink(run, on));
        if let Some(family) = self.family(run) {
            text = text.font_family(family);
        }
        if run.weight != 400 {
            text = text.font_weight(weight(run.weight));
        }
        if run.italic {
            text = text.italic();
        }
        if run.underline {
            text = text.underline();
        }
        if run.strike {
            text = text.line_through();
        }
        if run.spacing != 0. {
            text = text.letter_spacing(px(run.spacing));
        }
        if let Some(fill) = run.background.and_then(|c| self.fill(c, on)) {
            text = text.bg(fill.drawn);
        }
        text
    }

    fn ready(&self, source: &ImageSource) -> Option<std::sync::Arc<crate::ui::Picture>> {
        match source {
            ImageSource::Remote(url) => match self.images.store.remote(url) {
                Some(Remote::Ready(picture)) if self.images.allowed => Some(picture.clone()),
                _ => None,
            },
            source => Embedded::key(source).and_then(|key| self.images.embedded.get(&key)).cloned(),
        }
    }

    fn picture(&self, picture: &page::Picture, on: Ground) -> Option<AnyElement> {
        let ready = self.ready(&picture.source);
        let natural = ready.as_ref().and_then(|p| p.size());
        let ratio = match (picture.width, picture.height, natural) {
            (Length::Px(w), Some(h), _) if h > 0. => Some(w / h),
            (.., Some((w, h))) => Some(w / h),
            _ => picture.told.map(|(w, h)| w / h),
        };
        let mut width = match (picture.width, picture.height, ratio) {
            (Length::Auto, Some(h), Some(ratio)) => Length::Px(h * ratio),
            (Length::Auto, _, _) => natural.or(picture.told).map_or(Length::Auto, |(w, _)| Length::Px(w)),
            (width, ..) => width,
        };
        let mut most = picture.max_width;
        (width, most) = given(width, most);
        // Said this way round, its height is that of the width it gets and
        // not of all the room there was.
        if let (Length::Percent(100. ..), Length::Px(limit)) = (width, most) {
            (width, most) = (Length::Px(limit), Length::Auto);
        }

        let shell = |view: View| {
            let mut view = placed(spaced(view, picture.margin), picture.place);
            if picture.radius > 0. {
                view = view.rounded(px(picture.radius)).overflow_hidden();
            }
            if let Some(b) = picture.border {
                view = view.border(px(b.width)).border_color(self.rule(b.color, on));
            }
            self.pressed(view, picture)
        };

        if let Some(ready) = ready {
            let mut view = wide(shell(element::view()), width, most);
            // Dark lines on nothing: a logo that counts on the paper.
            if ready.is_dark_on_clear() && !self.theme.is_light && !on.kept {
                view = view.bg(solid(Rgba { r: 0xee, g: 0xee, b: 0xee, a: 255 })).rounded(px(picture.radius.max(4.)));
            }
            let mut image = element::image(ready.source()).w_full();
            match ratio {
                Some(ratio) => {
                    view = view.aspect_ratio(ratio);
                    image = image.h_full();
                }
                None => image = image.object_fit(nsh_core::ResizeMode::Contain),
            }
            return Some(view.child(image).into_element());
        }

        // Not here, or not asked for yet: its place, and what it says it shows.
        let note = match &picture.source {
            ImageSource::Remote(url) => match self.images.store.remote(url) {
                Some(Remote::Failed(why)) => Some(why.clone()),
                Some(Remote::Loading) if self.images.allowed => Some(tr("Loading\u{2026}").to_string()),
                _ => None,
            },
            _ => Some(tr("Image not available").to_string()),
        };
        let alt = if picture.alt.is_empty() { note.unwrap_or_default() } else { picture.alt.clone() };
        let tall = match (picture.height, width, ratio) {
            (Some(height), ..) => height,
            (None, Length::Px(w), Some(ratio)) => w / ratio,
            // As high as the pane makes it, which is more than a line.
            (None, _, Some(_)) => 32.,
            _ => 0.,
        };
        // Its height is all that is known: a square, as an icon is.
        if width == Length::Auto && alt.is_empty() && (12. ..=64.).contains(&tall) {
            width = Length::Px(tall);
        }
        let sized = width != Length::Auto;
        if alt.is_empty() && !(sized && tall > 0.) {
            return None;
        }
        let (tint, words) = if self.paper && !self.theme.is_light && !on.kept {
            (Hsla { h: 0., s: 0., l: 0.6, a: 0.12 }, self.theme.text_faint)
        } else if self.paper {
            (Hsla { h: 0., s: 0., l: 0.5, a: 0.1 }, Hsla { h: 0., s: 0., l: 0.45, a: 1. })
        } else {
            (self.theme.panel, self.theme.text_faint)
        };
        let mut view = wide(shell(element::view()), width, most)
            .flex_col()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .bg(tint);
        // As high as it will be, unless it is a banner the pane is too
        // narrow for, whose height is not known then.
        view = match ratio {
            Some(ratio) => view.aspect_ratio(ratio),
            None if tall > 0. => view.h(px(tall)),
            None => view.px(px(8.)).py(px(4.)),
        };
        if !alt.is_empty() && (tall == 0. || tall >= 14.) {
            view = view.child(
                element::text(SharedString::from(alt))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_center()
                    .number_of_lines(if tall > 0. { (tall / 16.).max(1.) as u32 } else { 3 })
                    .text_color(words),
            );
        }
        Some(view.into_element())
    }

    /// Opens what the picture links to, or the picture itself where it came
    /// with the letter.
    fn pressed(&self, view: View, picture: &page::Picture) -> View {
        if let Some(url) = &picture.link {
            return opens(view, url);
        }
        match self.images.viewer.press(&picture.source) {
            Some(press) => view
                .cursor_pointer()
                .tooltip(tooltip_box(tr("View or save this picture").into()))
                .on_press(move |_: &element::PressEvent| press()),
            None => view,
        }
    }
}

fn opens(view: View, url: &str) -> View {
    let to = url.to_owned();
    view.cursor_pointer()
        // A newsletter's are mostly tracking after the first line of it.
        .tooltip(tooltip_box(url.chars().take(120).collect::<String>().into()))
        .on_press(move |_: &element::PressEvent| crate::links::open(&to))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ThemeId, contrast};

    fn rgb(hex: u32) -> Rgba {
        Rgba { r: (hex >> 16) as u8, g: (hex >> 8) as u8, b: hex as u8, a: 255 }
    }

    fn run(color: Option<Rgba>) -> Run {
        Run {
            text: "x".into(),
            size: None,
            weight: 400,
            italic: false,
            underline: false,
            strike: false,
            color,
            background: None,
            family: None,
            spacing: 0.,
            link: None,
            picture: None,
        }
    }

    fn dark_themes() -> impl Iterator<Item = Theme> {
        ThemeId::ALL.into_iter().map(Theme::new).filter(|t| !t.is_light)
    }

    /// A width of 512 and a most of 512 is still a box in a pane of 250.
    #[test]
    fn a_fixed_width_leaves_the_pane_the_last_word() {
        let (px, share) = (Length::Px, Length::Percent);
        assert_eq!(given(px(512.), px(512.)), (px(512.), Length::Auto));
        assert_eq!(given(px(600.), px(480.)), (px(480.), Length::Auto));
        // These hold at any width of the pane already.
        for kept in [(share(100.), px(600.)), (px(600.), share(90.)), (px(600.), Length::Auto), (Length::Auto, px(600.))] {
            assert_eq!(given(kept.0, kept.1), kept);
        }
    }

    #[test]
    fn paper_and_words_are_turned_over_in_a_dark_theme() {
        for theme in dark_themes() {
            let palette = Palette { theme: &theme, paper: true };
            let paper = palette.paper();
            assert_eq!(paper.drawn, theme.background, "white is the theme's background");
            for ground in [paper, palette.ground(rgb(0xf6f6f6), paper), palette.ground(rgb(0xd3e3fd), paper), palette.ground(rgb(0xfcefd9), paper)] {
                assert!(!ground.kept && ground.drawn.l < 0.4, "{ground:?}");
                for ink in [None, Some(rgb(0x000000)), Some(rgb(0x222222)), Some(rgb(0xc2001a)), Some(rgb(0x1155cc))] {
                    let ink = palette.ink(&run(ink), ground);
                    assert!(contrast(ink, ground.drawn) >= 4.5, "{:?} on {:?}", ink, ground.drawn);
                }
            }
            // Faint stays fainter than the words, and can be read.
            let (words, faint) = (palette.ink(&run(Some(rgb(0x222222))), paper), palette.ink(&run(Some(rgb(0x8c8c8c))), paper));
            assert!(faint.l < words.l && contrast(faint, paper.drawn) >= 2.8, "{faint:?}");
        }
    }

    #[test]
    fn a_button_keeps_its_colour_and_its_words() {
        let theme = Theme::new(ThemeId::Dark);
        let palette = Palette { theme: &theme, paper: true };
        for fill in [0x1f883d, 0x0b57d0, 0xff3c00, 0x000000, 0x51c0e8] {
            let button = palette.ground(rgb(fill), palette.paper());
            assert!(button.kept);
            assert_eq!(button.drawn, solid(rgb(fill)));
            assert_eq!(palette.ink(&run(Some(WHITE)), button), solid(WHITE), "white on #{fill:06x}");
        }
        // A yellow one has dark words, and they stay dark.
        let yellow = palette.ground(rgb(0xffc107), palette.paper());
        assert!(palette.ink(&run(Some(rgb(0x111111))), yellow).l < 0.2);
    }

    #[test]
    fn a_letter_made_dark_stays_as_it_is() {
        let theme = Theme::new(ThemeId::Dark);
        let palette = Palette { theme: &theme, paper: true };
        let night = palette.ground(rgb(0x101014), palette.paper());
        assert_eq!(night.drawn, solid(rgb(0x101014)));
        assert_eq!(palette.ink(&run(Some(rgb(0xe8e8e8))), night), solid(rgb(0xe8e8e8)));
        // A white card on it is turned over, and its black words with it.
        let card = palette.ground(WHITE, night);
        assert!(palette.ink(&run(Some(rgb(0))), card).l > 0.8);
    }

    #[test]
    fn a_light_theme_draws_what_the_sender_sent() {
        let theme = Theme::new(ThemeId::Light);
        let palette = Palette { theme: &theme, paper: true };
        let ground = palette.ground(rgb(0xf6f6f6), palette.paper());
        assert_eq!(ground.drawn, solid(rgb(0xf6f6f6)));
        assert_eq!(palette.ink(&run(Some(rgb(0x999999))), ground), solid(rgb(0x999999)));
        assert_eq!(palette.rule(rgb(0xededed), ground), solid(rgb(0xededed)));
    }

    #[test]
    fn plain_words_in_black_are_as_bright_as_the_window_s_own() {
        let theme = Theme::new(ThemeId::Dark);
        let palette = Palette { theme: &theme, paper: false };
        assert!(palette.ink(&run(Some(rgb(0))), palette.paper()).l > 0.9);
    }
}
