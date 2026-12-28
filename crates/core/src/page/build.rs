//! From the letter's tree to the boxes that are drawn.

use super::css::Sheet;
use super::dom::{self, Content, Element};
use super::style::{Display, Float, Inherited, Inside, Style, attribute_length, style};
use super::{
    Align, Block, Border, Cell, Frame, Grid, Length, Line, Node, Page, Picture, Place, Run, Sides, Text, Track,
};
use crate::html::{Rgba, SpanStyle, is_invisible, linkify, parse_image_source, picture_name};

/// A link its sender gave no colour: Gmail's.
pub const LINK: Rgba = Rgba { r: 0x11, g: 0x55, b: 0xcc, a: 255 };

/// A letter with more in it than this is shown as plain blocks instead.
const MOST_NODES: usize = 12_000;

/// Whether an address is one a letter's link may open.
pub(super) fn opens(address: &str) -> bool {
    let scheme = address.split(':').next().unwrap_or("").to_ascii_lowercase();
    matches!(scheme.as_str(), "http" | "https" | "mailto") && address.contains(':')
}

/// How wide what a thing is in is.
#[derive(Clone, Copy)]
struct Room {
    width: f32,
    /// Somebody said so; otherwise it is a guess at the reading pane's.
    known: bool,
}

/// Lays out `html`. None where there is nothing to lay out, or too much.
pub fn page(html: &str) -> Option<Page> {
    let (body, styles) = dom::parse(html);
    let mut sheet = Sheet::default();
    for css in &styles {
        sheet.add(css);
    }
    let mut build = Builder { sheet, path: Vec::new(), lists: Vec::new(), count: 0, designed: false };
    let room = Room { width: 700., known: false };
    let mut look = build.style(&body, &Inherited::default(), room, None);
    // What the letter says of its own edge; a browser's is 8.
    let bare = look.margin.is_zero();
    let mut flow = Flow::new(&look.text);
    build.path.push(&body);
    build.children(&body, &look.text, room, &mut flow);
    let mut nodes = flow.finish();
    if build.count > MOST_NODES || nodes.is_empty() {
        return None;
    }
    // The letter goes to the very edge where it draws something of its own
    // there, and not where that would leave its words against it.
    let to_edge = bare && !nodes.iter().any(|node| words_at_edge(node, 0.));
    if !to_edge {
        look.margin = Sides::all(12.);
    }
    let background = look.background.filter(|b| !is_white(*b));
    if !look.padding.is_zero() {
        let frame = Frame { padding: look.padding, ..Frame::default() };
        nodes = vec![Node::Box(Box::new(Block { frame, children: nodes, ..Block::default() }))];
    }
    Some(Page { background, designed: build.designed || background.is_some(), margin: look.margin, nodes })
}

/// Whether there are words within a few points of the left edge of `node`,
/// which is `left` from the letter's.
fn words_at_edge(node: &Node, left: f32) -> bool {
    let inside = |frame: &Frame| {
        let narrow = matches!(frame.width, Length::Px(w) if w < 700.) || frame.max_width != Length::Auto;
        let centered = narrow && matches!(frame.place, Place::Center | Place::End);
        (!centered).then_some(left + frame.margin.left + frame.padding.left).filter(|left| *left < 8.)
    };
    match node {
        Node::Text(text) => text.align == Align::Start,
        Node::Image(_) => false,
        Node::Box(block) => {
            inside(&block.frame).is_some_and(|left| block.children.iter().any(|n| words_at_edge(n, left)))
        }
        Node::Line(line) => line.align == Align::Start && line.items.first().is_some_and(|n| words_at_edge(n, left)),
        Node::Grid(grid) => inside(&grid.frame).is_some_and(|left| {
            grid.cells.iter().filter(|c| c.column == 0).any(|c| {
                left + c.block.frame.padding.left < 8. && c.block.children.iter().any(|n| words_at_edge(n, left))
            })
        }),
    }
}

fn is_white(color: Rgba) -> bool {
    color.a < 8 || color.r >= 250 && color.g >= 250 && color.b >= 250
}

struct Builder<'a> {
    sheet: Sheet,
    /// The elements this is in, outermost first.
    path: Vec<&'a Element>,
    /// The number of the next item of each list this is in.
    lists: Vec<i32>,
    count: usize,
    designed: bool,
}

enum Item {
    Run(Run, f32),
    Break(f32),
    Node(Node, Option<Align>),
}

/// The content of one box as it is gathered.
struct Flow {
    nodes: Vec<Node>,
    inline: Vec<Item>,
    /// The words of the box itself, which every line is at least as high as.
    base: Inherited,
    /// The last thing was a space, or nothing yet: another is not drawn.
    space: bool,
    floats: Vec<(Node, Float)>,
    /// Where one thing floats with what follows it at its side.
    beside: Option<usize>,
    /// The last node was in a line: its margins meet no others.
    from_line: bool,
    /// Whether all of the words of the line so far are to stay on one.
    whole: Option<bool>,
}

impl Flow {
    fn new(base: &Inherited) -> Self {
        Self {
            nodes: Vec::new(),
            inline: Vec::new(),
            base: base.clone(),
            space: true,
            floats: Vec::new(),
            beside: None,
            from_line: false,
            whole: None,
        }
    }

    fn push(&mut self, mut node: Node) {
        self.end_line();
        self.end_floats();
        let from_line = std::mem::take(&mut self.from_line);
        // Margins that meet are one, as high as the higher.
        if !from_line
            && let Some(next) = margin(&mut node)
            && let Some(last) = self.nodes.last_mut().and_then(margin)
        {
            let between = one_margin(last.bottom, next.top);
            // With nothing between its own two either, all of them are.
            if is_hollow(&node) {
                last.bottom = one_margin(between, margin(&mut node).map_or(0., |m| m.bottom));
                return;
            }
            if let Some(next) = margin(&mut node) {
                next.top = between;
            }
            last.bottom = 0.;
        }
        self.nodes.push(node);
    }

    fn end_floats(&mut self) {
        if self.floats.is_empty() {
            return;
        }
        self.end_beside();
        let floats = std::mem::take(&mut self.floats);
        let right = floats.iter().filter(|(_, f)| *f == Float::Right).count();
        let left = floats.len() - right;
        let small = floats.len() == 1
            && is_narrow(&floats[0].0);
        let (mut items, rights): (Vec<_>, Vec<_>) =
            floats.into_iter().partition(|(_, f)| *f == Float::Left);
        // The first to float right is the furthest right.
        items.extend(rights.into_iter().rev());
        self.beside = small.then_some(self.nodes.len());
        self.nodes.push(Node::Line(Line {
            items: items.into_iter().map(|(n, _)| n).collect(),
            align: if left == 0 { Align::End } else { Align::Start },
            down: Align::Start,
            apart: left > 0 && right > 0,
            gap: 0.,
            wrap: true,
        }));
    }

    /// Puts what came after a floating thing at its side.
    fn end_beside(&mut self) {
        let Some(at) = self.beside.take() else { return };
        if at + 1 >= self.nodes.len() {
            return;
        }
        let children = self.nodes.split_off(at + 1);
        let Some(Node::Line(line)) = self.nodes.last_mut() else { return };
        let words = Node::Box(Box::new(Block { children, ..Block::default() }));
        line.wrap = false;
        if line.align == Align::End {
            line.items.insert(0, words);
        } else {
            line.items.push(words);
        }
        line.align = Align::Start;
    }

    fn end_line(&mut self) {
        let mut items = std::mem::take(&mut self.inline);
        self.space = true;
        while let Some(Item::Run(run, _)) = items.last_mut() {
            let length = run.text.trim_end_matches(' ').len();
            run.text.truncate(length);
            if !run.text.is_empty() || run.picture.is_some() {
                break;
            }
            items.pop();
        }
        // The break a block ends with starts no line.
        let had_break = matches!(items.last(), Some(Item::Break(_)));
        if had_break && items.len() > 1 {
            items.pop();
        }
        if items.is_empty() {
            return;
        }
        self.end_floats();
        self.from_line = true;

        let mut words: Vec<Item> = Vec::new();
        let mut line: Vec<Item> = Vec::new();
        for item in items {
            if let Item::Break(height) = item {
                self.lay(&mut words, std::mem::take(&mut line));
                words.push(Item::Break(height));
            } else {
                line.push(item);
            }
        }
        self.lay(&mut words, line);
        self.lay_words(words);
        self.whole = None;
    }

    /// Adds one line to `words`, or, where it has a box in it, lays out what
    /// came before and then the line.
    fn lay(&mut self, words: &mut Vec<Item>, mut line: Vec<Item>) {
        badges_among_words(&mut line);
        if !line.iter().any(|i| matches!(i, Item::Node(..))) {
            words.extend(line);
            return;
        }
        let mut before = std::mem::take(words);
        if matches!(before.last(), Some(Item::Break(_))) {
            before.pop();
        }
        self.lay_words(before);

        let align = self.base.align;
        let mut down = None;
        let mut nodes: Vec<Node> = Vec::new();
        let mut run: Vec<Item> = Vec::new();
        for item in line {
            match item {
                Item::Node(node, d) => {
                    if let Some(text) = self.words(std::mem::take(&mut run)) {
                        nodes.push(Node::Text(text));
                    }
                    down = down.or(d);
                    nodes.push(node);
                }
                other => run.push(other),
            }
        }
        if let Some(text) = self.words(run) {
            nodes.push(Node::Text(text));
        }
        // Icons in a row stand a space apart.
        for at in 1..nodes.len().saturating_sub(1) {
            if matches!((&nodes[at - 1], &nodes[at + 1]), (Node::Image(_), Node::Image(_)))
                && let Node::Text(text) = &mut nodes[at]
                && let [run] = text.runs.as_mut_slice()
                && run.text == " "
            {
                run.text = "\u{a0}".into();
            }
        }
        // Spaces between boxes are the boxes' own business; hard ones are room
        // somebody wanted there.
        nodes.retain(|n| !matches!(n, Node::Text(t) if t.runs.iter().all(|r| r.text.trim_matches([' ', '\n']).is_empty() && r.picture.is_none())));
        let place = match align {
            Align::Start => Place::Start,
            Align::Center => Place::Center,
            Align::End => Place::End,
        };
        if nodes.len() == 1 {
            match &mut nodes[0] {
                Node::Image(p) => p.place = place,
                Node::Box(b) if b.frame.width != Length::Percent(100.) => b.frame.place = place,
                Node::Grid(g) if g.frame.width != Length::Percent(100.) => g.frame.place = place,
                _ => {}
            }
            self.nodes.append(&mut nodes);
            return;
        }
        for node in &mut nodes {
            match node {
                Node::Box(b) if b.frame.place == Place::Fill => {
                    b.frame.place = Place::Start;
                    if b.frame.width == Length::Auto {
                        b.frame.width = Length::Percent(100.);
                    }
                }
                Node::Text(t) => t.align = Align::Start,
                _ => {}
            }
        }
        self.nodes.push(Node::Line(Line {
            items: nodes,
            align,
            down: down.unwrap_or(Align::End),
            apart: false,
            gap: 0.,
            wrap: true,
        }));
    }

    fn lay_words(&mut self, items: Vec<Item>) {
        if let Some(text) = self.words(items) {
            self.nodes.push(Node::Text(text));
        }
    }

    fn words(&self, items: Vec<Item>) -> Option<Text> {
        if items.is_empty() {
            return None;
        }
        let mut line_height = 0f32;
        let mut runs: Vec<Run> = Vec::new();
        for item in items {
            match item {
                Item::Run(run, height) => {
                    line_height = line_height.max(height);
                    match runs.last_mut() {
                        Some(last) if same_look(last, &run) => last.text.push_str(&run.text),
                        _ => runs.push(run),
                    }
                }
                Item::Break(height) => {
                    line_height = line_height.max(height);
                    match runs.last_mut().filter(|r| r.picture.is_none()) {
                        Some(last) => {
                            let length = last.text.trim_end_matches(' ').len();
                            last.text.truncate(length);
                            last.text.push('\n');
                        }
                        None => runs.push(run_of(&self.base, "\n".into())),
                    }
                }
                Item::Node(..) => {}
            }
        }
        runs.retain(|r| !r.text.is_empty() || r.picture.is_some());
        if runs.is_empty() {
            return None;
        }
        if self.base.size >= 1. {
            line_height = line_height.max(self.base.line());
        }
        if runs.iter().all(|r| r.text == "\n") {
            // A line with nothing on it is still a line high.
            let lines = runs.iter().map(|r| r.text.len()).sum::<usize>().max(1);
            runs = vec![run_of(&self.base, "\u{a0}\n".repeat(lines).trim_end_matches('\n').to_string())];
        }
        Some(Text { runs, align: self.base.align, line_height, no_wrap: self.whole.unwrap_or(self.base.no_wrap) })
    }

    fn finish(mut self) -> Vec<Node> {
        self.end_line();
        self.end_floats();
        self.end_beside();
        self.nodes
    }
}

/// Whether there is room for words beside it.
fn is_narrow(node: &Node) -> bool {
    let narrow = |length: Length| matches!(length, Length::Px(w) if w < 360.);
    match node {
        Node::Box(b) => {
            narrow(b.frame.width)
                || narrow(b.frame.max_width)
                || b.frame.width == Length::Auto && matches!(b.children.as_slice(), [one @ Node::Image(_)] if is_narrow(one))
        }
        Node::Grid(g) => narrow(g.frame.width),
        Node::Image(p) => narrow(p.width) || narrow(p.max_width),
        _ => false,
    }
}

fn same_look(a: &Run, b: &Run) -> bool {
    a.picture.is_none()
        && b.picture.is_none()
        && a.size == b.size
        && a.weight == b.weight
        && a.italic == b.italic
        && a.underline == b.underline
        && a.strike == b.strike
        && a.color == b.color
        && a.background == b.background
        && a.family == b.family
        && a.spacing == b.spacing
        && a.link == b.link
}

fn run_of(look: &Inherited, text: String) -> Run {
    Run {
        text,
        size: (!look.size_unset).then_some(look.size),
        weight: look.weight,
        italic: look.italic,
        underline: look.underline,
        strike: look.strike,
        color: look.color,
        background: look.mark,
        family: look.family,
        spacing: look.spacing,
        link: look.link.clone(),
        picture: None,
    }
}

/// Room beside words in the middle of a line, in spaces: what stands between
/// the links of a footer.
fn gap(width: f32, look: &Inherited, flow: &mut Flow) {
    let space = look.size * 0.28;
    if width < 3. || space < 1. {
        return;
    }
    let count = (width / space).round().clamp(1., 20.) as usize;
    let mut words = look.clone();
    (words.link, words.underline, words.strike) = (None, false, false);
    flow.inline.push(Item::Run(run_of(&words, "\u{a0}".repeat(count)), look.line()));
}

/// `text` in raised or lowered characters, where there are such for all of it.
fn shifted(text: &str, raised: bool) -> Option<String> {
    const RAISED: &str = "\u{2070}\u{b9}\u{b2}\u{b3}\u{2074}\u{2075}\u{2076}\u{2077}\u{2078}\u{2079}";
    text.chars()
        .map(|c| match (c, raised) {
            ('0'..='9', true) => RAISED.chars().nth(c as usize - '0' as usize),
            ('0'..='9', false) => char::from_u32(0x2080 + c as u32 - '0' as u32),
            ('*' | '\u{ae}' | '\u{2122}' | '\u{2020}' | ' ' | ',', true) => Some(c),
            _ => None,
        })
        .collect()
}

fn margin(node: &mut Node) -> Option<&mut Sides> {
    match node {
        Node::Box(block) => Some(&mut block.frame.margin),
        Node::Grid(grid) => Some(&mut grid.frame.margin),
        _ => None,
    }
}

/// Whether it is only its margins.
fn is_hollow(node: &Node) -> bool {
    matches!(node, Node::Box(b) if b.children.is_empty()
        && b.marker.is_none()
        && Frame { margin: Sides::default(), ..b.frame.clone() }.is_plain())
}

/// A code or a tag in the middle of a sentence is words on a fill, which go
/// on to the next line with the others; as a box it would break the sentence.
fn badges_among_words(line: &mut Vec<Item>) {
    let is_words = |item: &Item| matches!(item, Item::Run(run, _) if run.picture.is_some() || !run.text.trim().is_empty());
    if !line.iter().any(is_words) {
        return;
    }
    let mut out = Vec::with_capacity(line.len());
    for item in std::mem::take(line) {
        match item {
            Item::Node(Node::Box(b), _) if is_badge(&b) => {
                let Block { frame, mut children, .. } = *b;
                let Some(Node::Text(text)) = children.pop() else { continue };
                let height = text.line_height;
                let mut runs = text.runs;
                for run in &mut runs {
                    run.background = run.background.or(frame.background);
                }
                let space = |width: f32, run: &Run| {
                    let size = run.size.unwrap_or(super::TEXT_SIZE);
                    "\u{a0}".repeat((width / (size * 0.28).max(1.)).round().clamp(0., 6.) as usize)
                };
                if let Some(first) = runs.first_mut() {
                    first.text.insert_str(0, &space(frame.padding.left, first));
                }
                if let Some(last) = runs.last_mut() {
                    last.text.push_str(&space(frame.padding.right, last));
                }
                out.extend(runs.into_iter().map(|run| Item::Run(run, height)));
            }
            other => out.push(other),
        }
    }
    *line = out;
}

fn is_badge(block: &Block) -> bool {
    let frame = &block.frame;
    let [Node::Text(text)] = block.children.as_slice() else { return false };
    frame.background.is_some()
        && frame.gradient.is_none()
        && frame.picture.is_none()
        && frame.borders.iter().all(Option::is_none)
        && frame.width == Length::Auto
        && frame.min_height <= 0.
        && frame.padding.down() < 12.
        && text.runs.iter().all(|r| r.picture.is_none() && !r.text.contains('\n'))
}

fn one_margin(a: f32, b: f32) -> f32 {
    if a >= 0. && b >= 0. {
        a.max(b)
    } else if a < 0. && b < 0. {
        a.min(b)
    } else {
        a + b
    }
}

impl<'a> Builder<'a> {
    fn style(&mut self, element: &Element, outer: &Inherited, room: Room, cell_padding: Option<f32>) -> Style {
        let declarations = self.sheet.declarations(element, &self.path);
        style(element, &declarations, outer, room.width, cell_padding)
    }

    fn children(&mut self, element: &'a Element, look: &Inherited, room: Room, flow: &mut Flow) {
        for child in &element.children {
            if self.count > MOST_NODES {
                return;
            }
            match child {
                Content::Text(text) => self.text(text, look, flow),
                Content::Element(child) => self.element(child, look, room, flow),
            }
        }
    }

    fn text(&mut self, text: &str, look: &Inherited, flow: &mut Flow) {
        if look.size < 1. {
            return;
        }
        let mut out = String::with_capacity(text.len());
        if look.keep_spaces {
            out.extend(text.chars().filter(|c| *c != '\r' && !is_invisible(*c)));
            flow.space = false;
        } else {
            for c in text.chars() {
                if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c') {
                    if !flow.space {
                        out.push(' ');
                        flow.space = true;
                    }
                } else if !is_invisible(c) && !(c == '\u{200c}' && (flow.space || out.ends_with(['\u{a0}', '\u{200c}']))) {
                    out.push(c);
                    flow.space = false;
                }
            }
        }
        if out.is_empty() {
            return;
        }
        if out != " " {
            flow.whole = Some(flow.whole.unwrap_or(true) && look.no_wrap);
        }
        if look.upper {
            out = out.to_uppercase();
        } else if look.lower {
            out = out.to_lowercase();
        }
        self.count += 1;
        // A footnote's number, where there is a character of it raised or
        // lowered: a run cannot be moved up or down.
        if let Some(raised) = look.raised
            && let Some(small) = shifted(&out, raised)
        {
            let mut whole = look.clone();
            whole.size = look.size / 0.83;
            let line = whole.line();
            flow.inline.push(Item::Run(run_of(&whole, small), line));
            return;
        }
        let line = look.line();
        if look.link.is_none() && out.contains("://") {
            for span in linkify(&out, SpanStyle::default()) {
                let mut run = run_of(look, span.text);
                if span.link.is_some() {
                    run.link = span.link;
                    run.color = Some(LINK);
                    run.underline = true;
                }
                flow.inline.push(Item::Run(run, line));
            }
            return;
        }
        flow.inline.push(Item::Run(run_of(look, out), line));
    }

    fn element(&mut self, element: &'a Element, outer: &Inherited, room: Room, flow: &mut Flow) {
        match element.name.as_str() {
            "br" => {
                flow.inline.push(Item::Break(if outer.size < 1. { 0. } else { outer.line() }));
                flow.space = true;
                return;
            }
            "wbr" | "col" | "colgroup" | "area" | "track" => return,
            _ => {}
        }
        let look = self.style(element, outer, room, None);
        if look.hidden || (look.clips && matches!(look.height, Length::Px(h) if h < 1.)) {
            return;
        }
        if element.name == "img" {
            self.image(element, &look, outer, flow);
            return;
        }

        let mut display = look.display;
        if display == Display::Inline {
            // A badge, or a button made of an `<a>` with room around its words.
            let boxed = look.padding.across() >= 6.
                && (look.background.is_some() || look.gradient.is_some() || look.borders[0].is_some());
            if boxed {
                display = Display::InlineBlock;
            }
        }
        // As wide as what it is in, there is no side to float to.
        let floats = look.float != Float::None && !matches!(look.width, Length::Percent(p) if p >= 100.);
        if floats && display != Display::None {
            if look.clear {
                flow.end_line();
                flow.end_floats();
                flow.end_beside();
            }
            if let Some(node) = self.one(element, look.clone(), outer, room, true) {
                flow.end_line();
                flow.floats.push((node, look.float));
            }
            return;
        }
        match display {
            Display::None => {}
            Display::Inline => {
                let mut text = look.text;
                text.align = outer.align;
                text.places = outer.places;
                text.down = outer.down;
                text.mark = look.background.or(outer.mark);
                self.path.push(element);
                gap(look.margin.left + look.padding.left, &text, flow);
                self.children(element, &text, room, flow);
                gap(look.margin.right + look.padding.right, &text, flow);
                self.path.pop();
            }
            Display::InlineBlock => {
                let down = look.text.down;
                if let Some(node) = self.one(element, look, outer, room, true) {
                    flow.inline.push(Item::Node(node, down));
                    flow.space = false;
                }
            }
            Display::Block => {
                if look.clear {
                    flow.end_line();
                    flow.end_floats();
                    flow.end_beside();
                }
                flow.end_line();
                for node in self.block(element, look, outer, room, false) {
                    flow.push(node);
                }
            }
        }
    }

    /// What `block` makes as one node, for where only one can go.
    fn one(&mut self, element: &'a Element, look: Style, outer: &Inherited, room: Room, shrink: bool) -> Option<Node> {
        let mut nodes = self.block(element, look, outer, room, shrink);
        if nodes.len() > 1 {
            let frame = Frame { place: Place::Start, ..Frame::default() };
            return Some(Node::Box(Box::new(Block { frame, children: nodes, ..Block::default() })));
        }
        nodes.pop()
    }

    /// The box of an element, or what is in it where the box would not show.
    /// `shrink`: it is as wide as its content where nothing says how wide.
    fn block(
        &mut self,
        element: &'a Element,
        look: Style,
        outer: &Inherited,
        room: Room,
        shrink: bool,
    ) -> Vec<Node> {
        self.count += 1;
        let mut frame = self.frame(&look, outer, shrink || look.inside == Inside::Table);
        // The whole of a button is the link, not only its words.
        let own_link = element.name == "a" || (outer.link.is_some() && frame.is_painted());
        frame.link = look.text.link.clone().filter(|_| own_link && frame.is_painted());

        let inside = room_in(&frame, &look, room);
        // A column that leaves an edge free at both sides does so in a pane too
        // narrow for it as well, where its words were against the border.
        if room.known
            && frame.place == Place::Center
            && frame.max_width == Length::Auto
            && let Length::Px(px) = frame.width
            && (0.75..1.).contains(&(px / room.width))
        {
            frame.max_width = Length::Percent(px / room.width * 100.);
        }
        if look.inside == Inside::Table {
            return self.table(element, look, frame, inside, room.width);
        }

        let mut marker = None;
        let mut marker_inside = None;
        let list = matches!(element.name.as_str(), "ul" | "ol");
        if list {
            let start = element.attr("start").and_then(|n| n.trim().parse().ok()).unwrap_or(1);
            self.lists.push(start);
        }
        if element.name == "li" {
            let n = self.lists.last_mut().map_or(1, |n| {
                *n += 1;
                *n - 1
            });
            let mark = look.text.marks.mark(n);
            if !look.text.no_marker {
                let mut words = look.text.clone();
                (words.link, words.underline, words.mark) = (None, false, None);
                if look.text.marker_inside {
                    marker_inside = Some(run_of(&words, format!("{mark}\u{a0}\u{a0} ")));
                } else {
                    marker = Some((mark.clone(), run_of(&words, mark)));
                }
            }
        }

        self.path.push(element);
        let mut text = look.text.clone();
        text.mark = None;
        let mut children = if look.inside == Inside::Flex && !look.flex_column {
            self.flex(element, &look, &text, inside)
        } else {
            let mut flow = Flow::new(&text);
            flow.inline.extend(marker_inside.map(|run| Item::Run(run, text.line())));
            self.children(element, &text, inside, &mut flow);
            flow.finish()
        };
        self.path.pop();
        if list {
            self.lists.pop();
        }

        if children.is_empty() && frame.min_height <= 0. && marker.is_none() {
            let shown = frame.is_painted() && (frame.padding.down() > 0. || frame.borders.iter().any(Option::is_some));
            if !shown {
                // Nothing to see, but what is around it is kept apart.
                let apart = one_margin(frame.margin.top, frame.margin.bottom);
                if shrink || apart <= 0. {
                    return Vec::new();
                }
                let margin = Sides { bottom: apart, ..Sides::default() };
                return vec![Node::Box(Box::new(Block { frame: Frame { margin, ..Frame::default() }, ..Block::default() }))];
            }
        }

        // The first and last child's margins are outside a box with nothing
        // between its edge and theirs.
        if !shrink && !look.clips {
            if frame.padding.top <= 0. && frame.borders[0].is_none()
                && let Some(first) = children.first_mut().and_then(margin)
            {
                frame.margin.top = one_margin(frame.margin.top, first.top);
                first.top = 0.;
            }
            if frame.padding.bottom <= 0. && frame.borders[2].is_none() && frame.min_height <= 0.
                && let Some(last) = children.last_mut().and_then(margin)
            {
                frame.margin.bottom = one_margin(frame.margin.bottom, last.bottom);
                last.bottom = 0.;
            }
        }
        self.note(&frame);
        if marker.is_none() {
            if frame.is_plain() {
                return children;
            }
            // Margins and nothing else: the one box in it can have them.
            let bare = Frame { margin: Sides::default(), ..frame.clone() }.is_plain();
            if bare && children.len() == 1 && frame.margin.across() == 0.
                && let Some(own) = margin(&mut children[0])
            {
                own.top += frame.margin.top;
                own.bottom += frame.margin.bottom;
                return children;
            }
        }
        vec![Node::Box(Box::new(Block { frame, marker, children, down: Align::Start }))]
    }

    /// Notes what shows that the letter was designed.
    fn note(&mut self, frame: &Frame) {
        self.designed |= frame.background.is_some_and(|b| !is_white(b))
            || frame.gradient.is_some()
            || frame.picture.is_some();
    }

    fn frame(&self, look: &Style, outer: &Inherited, shrink: bool) -> Frame {
        let across = look.padding.across() + side(look.borders[1]) + side(look.borders[3]);
        let down = look.padding.down() + side(look.borders[0]) + side(look.borders[2]);
        let whole = |length: Length, extra: f32| match length {
            Length::Px(px) if !look.border_box => Length::Px(px + extra),
            other => other,
        };
        let mut frame = Frame {
            margin: look.margin,
            padding: look.padding,
            background: look.background,
            gradient: look.gradient,
            picture: look.picture.clone(),
            borders: look.borders,
            radius: look.radius,
            width: whole(look.width, across),
            max_width: whole(look.max_width, across),
            min_width: whole(look.min_width, across),
            min_height: match whole(look.height, down) {
                Length::Px(px) if px > down => px,
                _ => 0.,
            }
            .max(look.min_height),
            ..Frame::default()
        };
        if frame.width == Length::Percent(100.) && frame.max_width == Length::Auto {
            frame.width = Length::Auto;
            return frame;
        }
        if frame.width == Length::Auto {
            if !shrink {
                if frame.max_width == Length::Auto {
                    return frame;
                }
                frame.width = Length::Percent(100.);
            }
        } else if frame.max_width == Length::Percent(100.) {
            frame.max_width = Length::Auto;
        }
        frame.place = if look.auto_left && look.auto_right {
            Place::Center
        } else if look.auto_left {
            Place::End
        } else if outer.places {
            match outer.align {
                Align::Start => Place::Start,
                Align::Center => Place::Center,
                Align::End => Place::End,
            }
        } else {
            Place::Start
        };
        frame
    }

    fn flex(&mut self, element: &'a Element, look: &Style, text: &Inherited, room: Room) -> Vec<Node> {
        let mut items = Vec::new();
        for child in &element.children {
            match child {
                Content::Text(words) if !words.trim().is_empty() => {
                    let mut flow = Flow::new(text);
                    self.text(words, text, &mut flow);
                    items.extend(flow.finish());
                }
                Content::Text(_) => {}
                Content::Element(child) => {
                    let mut flow = Flow::new(text);
                    self.element(child, text, room, &mut flow);
                    let mut nodes = flow.finish();
                    if nodes.len() == 1 {
                        items.append(&mut nodes);
                    } else if !nodes.is_empty() {
                        let frame = Frame { place: Place::Start, ..Frame::default() };
                        items.push(Node::Box(Box::new(Block { frame, children: nodes, ..Block::default() })));
                    }
                }
            }
        }
        if items.is_empty() {
            return items;
        }
        for item in &mut items {
            if let Node::Box(b) = item
                && b.frame.place == Place::Fill
            {
                b.frame.place = Place::Start;
            }
        }
        vec![Node::Line(Line {
            items,
            align: look.flex_across.unwrap_or(Align::Start),
            down: look.flex_down.unwrap_or(Align::Start),
            apart: look.apart,
            gap: look.column_gap,
            wrap: false,
        })]
    }

    fn image(&mut self, element: &Element, look: &Style, outer: &Inherited, flow: &mut Flow) {
        self.count += 1;
        let small = |length: Length| matches!(length, Length::Px(px) if px <= 2.);
        let named = |name: &str| element.attr(name).map(picture_name).filter(|text| !text.is_empty());
        let alt = named("alt").or_else(|| named("title")).unwrap_or("").to_string();
        // One pixel by one pixel tells the sender the letter was opened.
        if small(look.width) && small(look.height) {
            return;
        }
        let Some(source) = element.attr("src").and_then(parse_image_source) else {
            if !alt.is_empty() {
                self.text(&alt, &look.text, flow);
            }
            return;
        };
        let height = match look.height {
            Length::Px(px) if px > 0. => Some(px),
            _ => None,
        };
        if small(look.width) {
            // It only keeps what is around it apart.
            if let Some(height) = height {
                let frame = Frame { min_height: height, ..Frame::default() };
                flow.push(Node::Box(Box::new(Block { frame, ..Block::default() })));
            }
            return;
        }
        self.designed = true;
        let told = |name: &str| match element.attr(name).and_then(attribute_length) {
            Some(Length::Px(n)) if n > 2. => Some(n),
            _ => None,
        };
        let told = told("width").zip(told("height"));
        let auto = look.auto_left && look.auto_right;
        let place = match (auto, outer.places || look.display != Display::Block, outer.align) {
            (true, ..) | (_, true, Align::Center) => Place::Center,
            (_, true, Align::End) => Place::End,
            _ => Place::Start,
        };
        let picture = Picture {
            source,
            alt,
            width: look.width,
            max_width: look.max_width,
            height,
            told,
            margin: Sides {
                top: look.margin.top + look.padding.top,
                right: look.margin.right + look.padding.right,
                bottom: look.margin.bottom + look.padding.bottom,
                left: look.margin.left + look.padding.left,
            },
            radius: look.radius,
            border: look.borders[0],
            place,
            link: outer.link.clone(),
        };
        if look.float != Float::None {
            flow.end_line();
            flow.floats.push((Node::Image(Box::new(picture)), look.float));
            return;
        }
        if look.display == Display::Block {
            flow.push(Node::Image(Box::new(picture)));
            return;
        }
        // An emoji, or a mark before a word, goes on with the words.
        let line = outer.line();
        let among_words = height.is_some_and(|h| h <= line * 1.2)
            && matches!(flow.inline.last(), Some(Item::Run(run, _)) if !run.text.trim().is_empty());
        if among_words {
            let mut run = run_of(outer, String::new());
            run.picture = Some(Box::new(picture));
            flow.inline.push(Item::Run(run, line));
        } else {
            flow.inline.push(Item::Node(Node::Image(Box::new(picture)), look.text.down));
        }
        flow.space = false;
    }

    fn table(&mut self, element: &'a Element, look: Style, mut frame: Frame, room: Room, most: f32) -> Vec<Node> {
        let (gap, down) = if look.collapse { (0., 0.) } else { look.cell_spacing.unwrap_or((2., 2.)) };
        let padding = element.attr("cellpadding").and_then(super::css::number).unwrap_or(1.);
        let ruled = element.attr("border").and_then(super::css::number).is_some_and(|n| n > 0.);
        self.path.push(element);

        let mut table = Rows {
            cells: Vec::new(),
            widths: Vec::new(),
            empty: Vec::new(),
            taken: Vec::new(),
            row: 0,
            padding,
            ruled,
            sides: Vec::new(),
        };
        self.rows(element, &look.text, room, None, &mut table);
        self.path.pop();
        let Rows { mut cells, mut widths, empty, row: rows, sides, .. } = table;
        self.note(&frame);

        let mut out = sides;
        if cells.is_empty() {
            if frame.is_painted() && frame.min_height > 0. {
                out.push(Node::Box(Box::new(Block { frame, ..Block::default() })));
            }
            return out;
        }

        // Columns that only wider cells go over are not columns.
        let columns = widths.len();
        let starts: Vec<bool> = (0..columns as u16)
            .map(|c| c == 0 || cells.iter().any(|cell| cell.column == c))
            .collect();
        if starts.iter().any(|s| !s) {
            let new: Vec<u16> = starts
                .iter()
                .scan(0u16, |n, s| {
                    *n += u16::from(*s);
                    Some(*n - 1)
                })
                .collect();
            for cell in &mut cells {
                let end = usize::from(cell.column + cell.columns).min(columns);
                let last = new[end - 1];
                cell.column = new[usize::from(cell.column)];
                cell.columns = last - cell.column + 1;
            }
            let mut joined: Vec<Length> = Vec::new();
            for (width, start) in widths.iter().zip(&starts) {
                match (start, joined.last_mut()) {
                    (false, Some(last)) => {
                        *last = match (*last, *width) {
                            (Length::Px(a), Length::Px(b)) => Length::Px(a + b),
                            (Length::Percent(a), Length::Percent(b)) => Length::Percent(a + b),
                            (Length::Auto, b) => b,
                            (a, _) => a,
                        }
                    }
                    _ => joined.push(*width),
                }
            }
            widths = joined;
        }

        if widths.len() == 1 {
            // Most tables in mail are a box.
            if frame.width == Length::Auto && frame.place != Place::Fill
                && let Length::Px(px) = widths[0]
            {
                frame.width = Length::Px(px + frame.padding.across() + side(frame.borders[1]) + side(frame.borders[3]) + gap * 2.);
            }
            frame.padding.top += down;
            frame.padding.bottom += down;
            frame.padding.left += gap;
            frame.padding.right += gap;
            let mut first = true;
            let mut children: Vec<Node> = Vec::with_capacity(cells.len());
            for mut cell in cells {
                if !first {
                    cell.block.frame.margin.top += down;
                }
                first = false;
                if cell.block.frame.is_plain() {
                    children.append(&mut cell.block.children);
                } else if !(cell.block.children.is_empty()
                    && cell.block.frame.min_height <= 0.
                    && cell.block.frame.padding.down() <= 0.)
                {
                    children.push(Node::Box(Box::new(cell.block)));
                }
            }
            let ruled = frame.borders.iter().any(Option::is_some);
            if children.is_empty() && frame.min_height <= 0. && !ruled {
                return out;
            }
            // A table grows to what is in it, whatever it says of itself.
            if let Length::Px(own) = frame.width {
                let across = frame.padding.across() + side(frame.borders[1]) + side(frame.borders[3]);
                let inside = children.iter().map(wants).fold(0., f32::max).min(most.max(own));
                frame.width = Length::Px(own.max(inside + across));
            }
            if frame.is_plain() {
                out.append(&mut children);
            } else {
                out.push(Node::Box(Box::new(Block { frame, children, ..Block::default() })));
            }
            return out;
        }

        self.designed |= !look.collapse || rows > 1;
        let definite = frame.place == Place::Fill || frame.width != Length::Auto;
        let columns = tracks(&widths, &empty, definite, room);
        cells.retain(|c| {
            let b = &c.block;
            !(b.children.is_empty() && !b.frame.is_painted() && b.frame.min_height <= 0.)
        });
        out.push(Node::Grid(Box::new(Grid { frame, columns, cells, gap, down })));
        out
    }

    /// Goes through the rows in `element`, a table or a part of one.
    fn rows(
        &mut self,
        element: &'a Element,
        text: &Inherited,
        room: Room,
        behind: Option<Rgba>,
        table: &mut Rows,
    ) {
        for child in &element.children {
            let Content::Element(child) = child else { continue };
            match child.name.as_str() {
                "tbody" | "thead" | "tfoot" => {
                    let look = self.style(child, text, room, None);
                    if look.hidden {
                        continue;
                    }
                    self.path.push(child);
                    self.rows(child, &look.text, room, look.background.or(behind), table);
                    self.path.pop();
                }
                "tr" => {
                    let look = self.style(child, text, room, None);
                    if !look.hidden {
                        self.path.push(child);
                        self.row(child, &look, room, look.background.or(behind), table);
                        self.path.pop();
                    }
                }
                "td" | "th" => {
                    // A cell in no row of its own.
                    let look = Style { text: text.clone(), ..Style::default() };
                    self.cell(child, &look, room, behind, table);
                    table.end_row();
                }
                "colgroup" | "col" => {}
                _ => {
                    // A caption, and what browsers take out of the table.
                    let mut flow = Flow::new(text);
                    self.element(child, text, room, &mut flow);
                    table.sides.extend(flow.finish());
                }
            }
        }
    }

    fn row(&mut self, element: &'a Element, look: &Style, room: Room, behind: Option<Rgba>, table: &mut Rows) {
        let before = table.cells.len();
        for child in &element.children {
            if let Content::Element(child) = child
                && matches!(child.name.as_str(), "td" | "th")
            {
                self.cell(child, look, room, behind, table);
            }
        }
        if table.cells.len() == before {
            // A row of nothing keeps the others apart where it is that high.
            let Length::Px(min_height) = look.height else { return };
            if min_height <= 0. {
                return;
            }
            if table.widths.is_empty() {
                table.widths.push(Length::Auto);
                table.empty.push(true);
            }
            let frame = Frame { min_height, ..Frame::default() };
            table.cells.push(Cell {
                row: table.row,
                column: 0,
                rows: 1,
                columns: 1,
                block: Block { frame, ..Block::default() },
            });
        }
        table.end_row();
    }

    fn cell(&mut self, element: &'a Element, row: &Style, room: Room, behind: Option<Rgba>, table: &mut Rows) {
        self.count += 1;
        let mut look = self.style(element, &row.text, room, Some(table.padding));
        if look.hidden {
            return;
        }
        // A browser takes a cell that floats out of its row; in a row, all
        // that is left of it is the side it is on.
        if look.float == Float::Right {
            look.text.align = Align::End;
            look.text.places = true;
        }
        // Nothing is as wide as nothing.
        if look.width == Length::Px(0.) {
            look.width = Length::Auto;
        }
        let span = |name: &str| {
            element.attr(name).and_then(|n| n.trim().parse::<u16>().ok()).unwrap_or(1).clamp(1, 60)
        };
        let (columns, rows) = (span("colspan"), span("rowspan"));
        let mut column = 0;
        while table.taken.get(column).is_some_and(|n| *n > 0) {
            column += 1;
        }
        let end = column + usize::from(columns);
        if table.taken.len() < end {
            table.taken.resize(end, 0);
        }
        if table.widths.len() < end {
            table.widths.resize(end, Length::Auto);
            table.empty.resize(end, true);
        }
        for taken in &mut table.taken[column..end] {
            // This row is one of them.
            *taken = rows;
        }

        let mut frame = self.frame(&Style { width: Length::Auto, max_width: Length::Auto, min_width: Length::Auto, ..look.clone() }, &row.text, false);
        frame.margin = Sides::default();
        frame.place = Place::Fill;
        frame.background = frame.background.or(behind);
        if let Length::Px(px) = row.height {
            frame.min_height = frame.min_height.max(px);
        }
        for (own, of_row) in frame.borders.iter_mut().zip(row.borders).take(3).step_by(2) {
            *own = own.or(of_row);
        }
        if table.ruled {
            let line = Border { width: 1., color: Rgba { r: 0x80, g: 0x80, b: 0x80, a: 255 }, dashed: false };
            for side in &mut frame.borders {
                side.get_or_insert(line);
            }
        }

        let across = frame.padding.across() + side(frame.borders[1]) + side(frame.borders[3]);
        let width = match look.width {
            Length::Px(px) if !look.border_box => Length::Px(px + across),
            other => other,
        };
        if columns == 1 {
            let known = &mut table.widths[column];
            *known = match (*known, width) {
                (Length::Percent(a), Length::Percent(b)) => Length::Percent(a.max(b)),
                (Length::Percent(a), _) => Length::Percent(a),
                (_, Length::Percent(b)) => Length::Percent(b),
                (Length::Px(a), Length::Px(b)) => Length::Px(a.max(b)),
                (Length::Auto, b) => b,
                (a, Length::Auto) => a,
            };
        }

        let inside = Room {
            width: match width {
                Length::Px(px) => px.min(room.width) - across,
                Length::Percent(p) => room.width * p / 100. - across,
                Length::Auto => room.width - across,
            }
            .max(20.),
            // A cell with a neighbour is as wide as they leave it.
            known: matches!(width, Length::Px(_)) || room.known,
        };
        let mut text = look.text.clone();
        text.mark = None;
        text.down = None;
        self.path.push(element);
        let mut flow = Flow::new(&text);
        self.children(element, &text, inside, &mut flow);
        let mut children = flow.finish();
        self.path.pop();
        // What is in a cell keeps its margins in it.
        if let Some(first) = children.first_mut().and_then(margin) {
            frame.padding.top += first.top.max(0.);
            first.top = first.top.min(0.);
        }
        if let Some(last) = children.last_mut().and_then(margin) {
            frame.padding.bottom += last.bottom.max(0.);
            last.bottom = last.bottom.min(0.);
        }
        self.note(&frame);

        if !children.is_empty() {
            for empty in &mut table.empty[column..end] {
                *empty = false;
            }
        }
        table.cells.push(Cell {
            row: table.row,
            column: column as u16,
            rows,
            columns,
            block: Block { frame, marker: None, children, down: look.text.down.unwrap_or(Align::Center) },
        });
    }
}

struct Rows {
    cells: Vec<Cell>,
    widths: Vec<Length>,
    /// Columns nothing is in.
    empty: Vec<bool>,
    /// For how many rows yet, this one among them, a column is taken.
    taken: Vec<u16>,
    row: u16,
    padding: f32,
    ruled: bool,
    /// What is in the table and in no cell of it.
    sides: Vec<Node>,
}

impl Rows {
    fn end_row(&mut self) {
        self.row += 1;
        for taken in &mut self.taken {
            *taken = taken.saturating_sub(1);
        }
    }
}

fn side(border: Option<Border>) -> f32 {
    border.map_or(0., |b| b.width)
}

fn room_in(frame: &Frame, look: &Style, room: Room) -> Room {
    let across = frame.padding.across() + side(frame.borders[1]) + side(frame.borders[3]);
    let (mut width, mut known) = match frame.width {
        Length::Px(px) => (px.min(room.width.max(320.)), true),
        Length::Percent(p) => (room.width * p.min(100.) / 100., room.known),
        Length::Auto => (room.width - look.margin.across(), room.known),
    };
    if let Length::Px(px) = frame.max_width
        && px < width
    {
        (width, known) = (px, true);
    }
    // At least so wide, whatever it says of its width.
    match frame.min_width {
        Length::Px(px) => width = width.max(px.min(room.width)),
        Length::Percent(p) => width = width.max(room.width * p.min(100.) / 100.),
        Length::Auto => {}
    }
    Room { width: (width - across).max(20.), known }
}

/// How wide `node` says it is.
fn wants(node: &Node) -> f32 {
    let of = |frame: &Frame| match frame.width {
        Length::Px(px) => px + frame.margin.across(),
        _ => 0.,
    };
    match node {
        Node::Box(block) => of(&block.frame),
        Node::Grid(grid) => of(&grid.frame),
        Node::Line(line) => line.items.iter().map(wants).fold(0., f32::max),
        _ => 0.,
    }
}

/// The columns of a table, from the widths its cells ask for.
fn tracks(widths: &[Length], empty: &[bool], definite: bool, room: Room) -> Vec<Track> {
    let of = |f: fn(&Length) -> Option<f32>| widths.iter().filter_map(f).sum::<f32>();
    let fixed = of(|w| if let Length::Px(px) = w { Some(*px) } else { None });
    let share = of(|w| if let Length::Percent(p) = w { Some(*p) } else { None });
    let autos = widths.iter().filter(|w| **w == Length::Auto).count();
    let is_empty = |at: usize| empty.get(at).copied().unwrap_or(false);
    let filled_auto = widths.iter().enumerate().any(|(at, w)| *w == Length::Auto && !is_empty(at));

    widths
        .iter()
        .enumerate()
        .map(|(at, width)| match *width {
            Length::Auto if is_empty(at) => {
                if definite && !filled_auto { Track::Share(1.) } else { Track::Px(0.) }
            }
            Length::Auto if definite && share > 0. && fixed <= 0. && autos == 1 && share < 100. => Track::Rest,
            Length::Auto => Track::Auto,
            Length::Px(px) if !definite => Track::Px(px),
            Length::Px(px) => {
                if autos == 0 && share <= 0. || fixed > room.width && room.known {
                    Track::Share(px)
                } else if autos == 0 {
                    // With shares beside it, it has the rest.
                    Track::Share(px)
                } else if room.known {
                    Track::Percent(px / room.width * 100.)
                } else {
                    Track::Px(px)
                }
            }
            Length::Percent(_) if !definite => Track::Auto,
            Length::Percent(p) => {
                // Asking for all of it leaves the others what they need.
                if autos == 0 && fixed <= 0. || share >= 100. {
                    Track::Share(p)
                } else {
                    Track::Percent(p)
                }
            }
        })
        .collect()
}
