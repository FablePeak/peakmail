//! What an element looks like, worked out from its tag, its attributes and
//! the rules that apply to it.

use super::css::{Declaration, number, words};
use super::dom::Element;
use super::{Align, Border, Length, Sides, TEXT_SIZE};
use crate::html::{ImageSource, Rgba, parse_color, parse_image_source};

/// A face the reader has, for the many the senders name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Sans,
    Serif,
    Mono,
    Georgia,
    Verdana,
    Tahoma,
    Trebuchet,
    Segoe,
    Calibri,
    Consolas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Display {
    #[default]
    Inline,
    InlineBlock,
    Block,
    None,
}

/// How what is in an element is laid out, whatever it is itself among others:
/// an `inline-table` is a table in a line of words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Inside {
    #[default]
    Flow,
    Flex,
    Table,
}

/// What a list's items are marked with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Marks {
    #[default]
    Disc,
    Circle,
    Square,
    Numbers,
    /// Whether they are capitals.
    Letters(bool),
    Roman(bool),
}

impl Marks {
    fn named(value: &str) -> Option<Self> {
        words(value).iter().find_map(|word| {
            Some(match *word {
                "disc" => Self::Disc,
                "circle" => Self::Circle,
                "square" => Self::Square,
                "decimal" | "decimal-leading-zero" => Self::Numbers,
                "lower-alpha" | "lower-latin" => Self::Letters(false),
                "upper-alpha" | "upper-latin" => Self::Letters(true),
                "lower-roman" => Self::Roman(false),
                "upper-roman" => Self::Roman(true),
                _ => return None,
            })
        })
    }

    /// The mark of the item with number `n`.
    pub fn mark(self, n: i32) -> String {
        let cased = |text: String, capitals: bool| if capitals { text.to_uppercase() } else { text };
        match self {
            Self::Disc => "\u{2022}".into(),
            Self::Circle => "\u{25e6}".into(),
            Self::Square => "\u{25aa}".into(),
            Self::Letters(capitals) if n > 0 => {
                let (mut n, mut text) = (n, String::new());
                while n > 0 {
                    n -= 1;
                    text.insert(0, char::from(b'a' + (n % 26) as u8));
                    n /= 26;
                }
                cased(text, capitals) + "."
            }
            Self::Roman(capitals) if (1..4000).contains(&n) => {
                const PARTS: [(i32, &str); 13] = [
                    (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"),
                    (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
                ];
                let (mut n, mut text) = (n, String::new());
                for (value, part) in PARTS {
                    while n >= value {
                        text.push_str(part);
                        n -= value;
                    }
                }
                cased(text, capitals) + "."
            }
            _ => format!("{n}."),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Float {
    #[default]
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum LineHeight {
    Normal,
    Times(f32),
    Px(f32),
}

/// What the elements inside take over.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Inherited {
    pub color: Option<Rgba>,
    pub size: f32,
    /// Nothing has set the size yet.
    pub size_unset: bool,
    pub weight: u16,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub family: Option<Family>,
    pub line_height: LineHeight,
    pub align: Align,
    /// Somebody said where the words go, if only that it is the left.
    pub aligned: bool,
    /// The alignment is from an `align` attribute or a `<center>`, which
    /// places boxes too, where `text-align` moves only words.
    pub places: bool,
    pub upper: bool,
    pub lower: bool,
    pub spacing: f32,
    pub no_wrap: bool,
    pub keep_spaces: bool,
    pub no_marker: bool,
    /// A list's mark is the first of its words, not beside them.
    pub marker_inside: bool,
    pub marks: Marks,
    pub in_list: bool,
    /// Raised or lowered, by its own size: a footnote's number.
    pub raised: Option<bool>,
    pub link: Option<String>,
    /// The fill behind the words, from an element among them.
    pub mark: Option<Rgba>,
    /// `valign`, which a row gives its cells.
    pub down: Option<Align>,
}

impl Default for Inherited {
    fn default() -> Self {
        Self {
            color: None,
            size: TEXT_SIZE,
            size_unset: true,
            weight: 400,
            italic: false,
            underline: false,
            strike: false,
            family: None,
            line_height: LineHeight::Times(1.5),
            align: Align::Start,
            aligned: false,
            places: false,
            upper: false,
            lower: false,
            spacing: 0.,
            no_wrap: false,
            keep_spaces: false,
            no_marker: false,
            marker_inside: false,
            marks: Marks::Disc,
            in_list: false,
            raised: None,
            link: None,
            mark: None,
            down: None,
        }
    }
}

impl Inherited {
    /// How high a line of words this size is.
    pub fn line(&self) -> f32 {
        match self.line_height {
            LineHeight::Normal => (self.size * 1.17).ceil(),
            LineHeight::Times(n) => self.size * n,
            LineHeight::Px(px) => px,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Style {
    pub text: Inherited,
    pub display: Display,
    pub inside: Inside,
    pub hidden: bool,
    pub background: Option<Rgba>,
    pub gradient: Option<(f32, Rgba, Rgba)>,
    pub picture: Option<ImageSource>,
    pub margin: Sides,
    pub auto_left: bool,
    pub auto_right: bool,
    pub padding: Sides,
    pub borders: [Option<Border>; 4],
    pub edges: [Edge; 4],
    pub radius: f32,
    pub width: Length,
    pub max_width: Length,
    pub min_width: Length,
    pub height: Length,
    pub min_height: f32,
    pub float: Float,
    pub clear: bool,
    pub border_box: bool,
    pub clips: bool,
    pub collapse: bool,
    /// Beside each other, and one under another.
    pub cell_spacing: Option<(f32, f32)>,
    pub flex_column: bool,
    /// Between the items of a flex row.
    pub column_gap: f32,
    pub apart: bool,
    pub flex_down: Option<Align>,
    pub flex_across: Option<Align>,
}

/// One side's border as it is being told: the width, the colour and the kind
/// come in any order, and there is none without a kind.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Edge {
    width: Option<f32>,
    /// None for the words' colour.
    color: Option<Rgba>,
    /// Whether it is dashed.
    kind: Option<bool>,
}

impl Edge {
    fn border(self, text: Option<Rgba>) -> Option<Border> {
        let width = self.width.unwrap_or(3.);
        let color = self.color.or(text).unwrap_or(BLACK);
        // One that cannot be seen takes its room all the same.
        self.kind.filter(|_| width > 0.).map(|dashed| Border { width, color, dashed })
    }
}

const BLACK: Rgba = Rgba { r: 0, g: 0, b: 0, a: 255 };
const GREY: Rgba = Rgba { r: 0x80, g: 0x80, b: 0x80, a: 255 };

pub(super) fn heading_level(name: &str) -> Option<usize> {
    match name.as_bytes() {
        [b'h', n @ b'1'..=b'6'] => Some(usize::from(n - b'0')),
        _ => None,
    }
}

/// The look of `element` inside something with `outer`, given its
/// declarations, how wide what it is in is and, for a cell, the padding its
/// table gives it.
pub(super) fn style(
    element: &Element,
    declarations: &[Declaration],
    outer: &Inherited,
    room: f32,
    cell_padding: Option<f32>,
) -> Style {
    let mut s = Style { text: outer.clone(), ..Style::default() };
    s.text.down = None;
    s.of_tag(element, outer);
    if let Some(padding) = cell_padding {
        s.padding = Sides::all(padding);
    }
    s.of_attributes(element);

    // The size first: other measures may be in terms of it.
    for d in declarations {
        match d.name.as_str() {
            "font-size" => s.font_size(&d.value, outer.size),
            "font" => s.font(&d.value, outer.size),
            _ => {}
        }
    }
    if heading_level(&element.name).is_some() || element.name == "p" {
        // Their margins are in their own size.
        s.of_tag_margins(element);
    }
    for d in declarations {
        s.declare(d, outer, room);
    }
    s.borders = s.edges.map(|edge| edge.border(s.text.color));
    s
}

impl Style {
    fn of_tag(&mut self, element: &Element, outer: &Inherited) {
        let t = &mut self.text;
        match element.name.as_str() {
            "div" | "section" | "article" | "header" | "footer" | "main" | "aside" | "nav"
            | "address" | "figure" | "figcaption" | "body" | "dl" | "dt" | "details" | "summary"
            | "caption" | "fieldset" | "legend" => self.display = Display::Block,
            "dd" => {
                self.display = Display::Block;
                self.margin.left = 40.;
            }
            "center" => {
                self.display = Display::Block;
                t.align = Align::Center;
                t.places = true;
            }
            "p" => self.display = Display::Block,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.display = Display::Block;
                let level = heading_level(&element.name).unwrap_or(6);
                t.weight = 700;
                t.size = outer.size * [2., 1.5, 1.17, 1., 0.83, 0.67][level - 1];
                t.size_unset = false;
            }
            "blockquote" => {
                self.display = Display::Block;
                self.margin = Sides { top: outer.size, right: 40., bottom: outer.size, left: 40. };
            }
            "ul" | "ol" => {
                self.display = Display::Block;
                self.margin = Sides { top: outer.size, bottom: outer.size, ..Sides::default() };
                self.padding.left = 40.;
                t.no_marker = false;
                let kind = element.attr("type").unwrap_or("");
                t.marks = match (element.name.as_str(), kind) {
                    ("ol", "a" | "A") => Marks::Letters(kind == "A"),
                    ("ol", "i" | "I") => Marks::Roman(kind == "I"),
                    ("ol", _) => Marks::Numbers,
                    _ => Marks::named(&kind.to_ascii_lowercase()).unwrap_or(match outer.marks {
                        _ if !outer.in_list => Marks::Disc,
                        Marks::Circle | Marks::Square => Marks::Square,
                        _ => Marks::Circle,
                    }),
                };
                t.in_list = true;
            }
            "li" => self.display = Display::Block,
            "pre" => {
                self.display = Display::Block;
                self.margin = Sides { top: outer.size, bottom: outer.size, ..Sides::default() };
                t.keep_spaces = true;
                t.family = Some(Family::Mono);
            }
            "hr" => {
                self.display = Display::Block;
                self.margin = Sides { top: outer.size / 2., bottom: outer.size / 2., ..Sides::default() };
                self.edges[0] = Edge { width: Some(1.), color: Some(Rgba { a: 90, ..GREY }), kind: Some(false) };
            }
            "table" => {
                self.display = Display::Block;
                self.inside = Inside::Table;
                self.border_box = true;
                // An `align` around it places the table and does not go into
                // it, as browsers have it.
                if t.places {
                    t.align = Align::Start;
                    t.places = false;
                }
                t.no_wrap = false;
            }
            "tr" | "tbody" | "thead" | "tfoot" => {
                self.display = Display::Block;
                t.down = outer.down;
            }
            "td" => {
                self.display = Display::Block;
                t.down = outer.down;
            }
            "th" => {
                self.display = Display::Block;
                t.down = outer.down;
                t.weight = 700;
                if !t.aligned {
                    t.align = Align::Center;
                }
            }
            "b" | "strong" => t.weight = 700,
            "i" | "em" | "cite" | "dfn" | "var" => t.italic = true,
            "u" | "ins" => t.underline = true,
            "s" | "del" | "strike" => t.strike = true,
            "code" | "tt" | "kbd" | "samp" => t.family = Some(Family::Mono),
            "small" | "sub" | "sup" => {
                t.size = outer.size * 0.83;
                t.size_unset = false;
                t.raised = match element.name.as_str() {
                    "sup" => Some(true),
                    "sub" => Some(false),
                    _ => t.raised,
                };
            }
            "big" => {
                t.size = outer.size * 1.2;
                t.size_unset = false;
            }
            "mark" => t.mark = Some(Rgba { r: 255, g: 255, b: 0, a: 255 }),
            "a" => {
                if let Some(to) = element.attr("href").map(str::trim).filter(|h| crate::page::build::opens(h)) {
                    t.link = Some(to.to_string());
                    t.color = Some(super::build::LINK);
                    t.underline = true;
                }
            }
            "button" => {
                self.display = Display::InlineBlock;
                self.padding = Sides { top: 1., right: 6., bottom: 1., left: 6. };
            }
            _ => {}
        }
        if element.has("hidden") {
            self.hidden = true;
        }
    }

    fn of_tag_margins(&mut self, element: &Element) {
        let times = match heading_level(&element.name) {
            Some(level) => [0.67, 0.83, 1., 1.33, 1.67, 2.33][level - 1],
            None => 1.,
        };
        self.margin.top = self.text.size * times;
        self.margin.bottom = self.margin.top;
    }

    fn of_attributes(&mut self, element: &Element) {
        let name = element.name.as_str();
        // On anything else a browser does not look at these.
        let of_table = matches!(name, "table" | "tbody" | "thead" | "tfoot" | "tr" | "td" | "th");
        let sized = of_table || matches!(name, "img" | "hr");
        for (attr, value) in &element.attrs {
            let value = value.as_deref().unwrap_or("").trim();
            match attr.as_str() {
                "bgcolor" if of_table || name == "body" => self.background = color(value).or(self.background),
                "background" if of_table || name == "body" => {
                    self.picture = parse_image_source(value).or(self.picture.take());
                }
                "align" => {
                    let align = match value.to_ascii_lowercase().as_str() {
                        "center" | "middle" => Align::Center,
                        "right" => Align::End,
                        "left" => Align::Start,
                        _ => continue,
                    };
                    match (name, align) {
                        ("table" | "img", Align::Center) => {
                            (self.auto_left, self.auto_right) = (true, true);
                        }
                        ("table" | "img", Align::End) => self.float = Float::Right,
                        ("table" | "img", Align::Start) => self.float = Float::Left,
                        _ => {
                            self.text.align = align;
                            self.text.aligned = true;
                            self.text.places = true;
                        }
                    }
                }
                "valign" => self.text.down = down(value).or(self.text.down),
                "width" if sized => self.width = attribute_length(value).unwrap_or(self.width),
                "height" if sized && (name != "tr" || value != "0") => {
                    self.height = attribute_length(value).unwrap_or(self.height);
                }
                "border" if name == "table" || name == "img" => {
                    if let Some(width) = number(value).filter(|n| *n > 0.) {
                        let color = if name == "table" { GREY } else { BLACK };
                        self.edges = [Edge { width: Some(width), color: Some(color), kind: Some(false) }; 4];
                    }
                }
                "cellspacing" => self.cell_spacing = number(value).map(|n| (n, n)),
                "nowrap" => self.text.no_wrap = true,
                "color" if name == "font" => self.text.color = color(value).or(self.text.color),
                "face" if name == "font" => self.text.family = family(value).or(self.text.family),
                "size" if name == "font" => {
                    let size = match value {
                        "1" | "-2" => 10.,
                        "2" | "-1" => 13.,
                        "3" => 16.,
                        "4" | "+1" => 18.,
                        "5" | "+2" => 24.,
                        "6" | "+3" => 32.,
                        "7" | "+4" => 48.,
                        _ => continue,
                    };
                    self.text.size = size;
                    self.text.size_unset = false;
                }
                _ => {}
            }
        }
    }

    fn font_size(&mut self, value: &str, outer: f32) {
        let size = match value.trim().to_ascii_lowercase().as_str() {
            "xx-small" => 9.,
            "x-small" => 10.,
            "small" => 13.,
            "medium" => 16.,
            "large" => 18.,
            "x-large" => 24.,
            "xx-large" => 32.,
            "smaller" => outer * 0.83,
            "larger" => outer * 1.2,
            "inherit" => outer,
            other => match length(other, outer) {
                Some(Length::Px(px)) => px,
                Some(Length::Percent(p)) => outer * p / 100.,
                _ => return,
            },
        };
        self.text.size = size.clamp(0., 200.);
        self.text.size_unset = false;
    }

    /// `italic bold 14px/20px Arial, sans-serif`.
    fn font(&mut self, value: &str, outer: f32) {
        let words = words(value);
        let Some(at) = words.iter().position(|w| {
            let size = w.split('/').next().unwrap_or("");
            matches!(length(size, outer), Some(Length::Px(_) | Length::Percent(_)))
                && !size.chars().all(|c| c.is_ascii_digit())
        }) else {
            return;
        };
        let (size, line) = words[at].split_once('/').unwrap_or((words[at], ""));
        self.font_size(size, outer);
        self.text.line_height = LineHeight::Normal;
        if !line.is_empty() {
            self.line_height(line);
        }
        for word in &words[..at] {
            match word.to_ascii_lowercase().as_str() {
                "italic" | "oblique" => self.text.italic = true,
                word => self.weight(word),
            }
        }
        let family_words = words[at + 1..].join(" ");
        self.text.family = family(&family_words).or(self.text.family);
    }

    fn weight(&mut self, value: &str) {
        self.text.weight = match value {
            "bold" | "bolder" => 700,
            "normal" => 400,
            "lighter" => 300,
            n => match n.parse::<u16>() {
                Ok(n) => n.clamp(100, 900),
                Err(_) => return,
            },
        };
    }

    fn line_height(&mut self, value: &str) {
        let value = value.trim();
        self.text.line_height = match value.to_ascii_lowercase().as_str() {
            "normal" => LineHeight::Normal,
            _ => match (number(value), length(value, self.text.size)) {
                (Some(times), _) => LineHeight::Times(times),
                (_, Some(Length::Px(px))) => LineHeight::Px(px),
                (_, Some(Length::Percent(p))) => LineHeight::Px(self.text.size * p / 100.),
                _ => return,
            },
        };
    }

    fn declare(&mut self, d: &Declaration, outer: &Inherited, room: f32) {
        let em = self.text.size;
        let raw = d.value.as_str();
        let value = raw.to_ascii_lowercase();
        let value = value.as_str();
        let inherit = value == "inherit";
        // A share of what it is in, as points.
        let points = |v: &str| match length(v, em).or_else(|| calc(v, em, room)) {
            Some(Length::Px(px)) => Some(px),
            Some(Length::Percent(p)) => Some(room * p / 100.),
            _ => None,
        };
        match d.name.as_str() {
            "color" if inherit => self.text.color = outer.color,
            "color" => self.text.color = color(value).or(self.text.color),
            "font-family" => {
                self.text.family = family(value).or(self.text.family);
                // Faces that are a weight of another.
                match value.split(',').next().unwrap_or("").trim().trim_matches(['"', '\'']) {
                    "segoe ui light" => self.text.weight = 300,
                    "segoe ui semibold" => self.text.weight = 600,
                    _ => {}
                }
            }
            "font-weight" if inherit => self.text.weight = outer.weight,
            "font-weight" => self.weight(value),
            "font-style" => self.text.italic = value.starts_with("italic") || value.starts_with("oblique"),
            "line-height" if inherit => self.text.line_height = outer.line_height,
            "line-height" => self.line_height(value),
            "letter-spacing" => self.text.spacing = points(value).unwrap_or(0.),
            "text-decoration" | "text-decoration-line" => {
                if value.contains("none") {
                    // What the words around it have stays, as in a browser.
                    self.text.underline = outer.underline && outer.link.is_none();
                    self.text.strike = outer.strike;
                } else {
                    self.text.underline |= value.contains("underline");
                    self.text.strike |= value.contains("line-through");
                }
            }
            "text-transform" => {
                self.text.upper = value.starts_with("uppercase");
                self.text.lower = value.starts_with("lowercase");
            }
            "text-align" => {
                self.text.align = match value {
                    "center" | "-webkit-center" => Align::Center,
                    "right" | "end" => Align::End,
                    "left" | "start" | "justify" => Align::Start,
                    _ => return,
                };
                self.text.aligned = true;
                self.text.places = value == "-webkit-center";
            }
            "vertical-align" => {
                self.text.down = down(value).or(self.text.down);
                match value {
                    "super" => self.text.raised = Some(true),
                    "sub" => self.text.raised = Some(false),
                    _ => {}
                }
            }
            "white-space" => {
                self.text.no_wrap = matches!(value, "nowrap" | "pre");
                self.text.keep_spaces = value.starts_with("pre") || value == "break-spaces";
            }
            "list-style" | "list-style-type" => {
                self.text.no_marker = value.contains("none");
                self.text.marks = Marks::named(value).unwrap_or(self.text.marks);
                self.text.marker_inside |= value.contains("inside");
            }
            "list-style-position" => self.text.marker_inside = value == "inside",

            "display" => {
                self.hidden = false;
                let inside = match value {
                    "flex" | "inline-flex" => Inside::Flex,
                    _ => Inside::Flow,
                };
                // The rows of a `<table>` are a table, whatever it is called.
                if self.inside != Inside::Table {
                    self.inside = inside;
                }
                self.display = match value {
                    "none" => {
                        self.hidden = true;
                        return;
                    }
                    "block" | "list-item" | "table-row" | "grid" | "flow-root" | "table" | "flex" => Display::Block,
                    "inline" => Display::Inline,
                    // Beside each other, as cells are; a `<td>` is one as it is.
                    "table-cell" => {
                        self.text.down = self.text.down.or(Some(Align::Start));
                        Display::InlineBlock
                    }
                    "inline-block" | "inline-table" | "inline-flex" | "inline-grid" => Display::InlineBlock,
                    _ => return,
                };
            }
            "opacity" => self.hidden |= number(value) == Some(0.),
            "visibility" => self.hidden = value == "hidden" || value == "collapse",
            "float" => {
                self.float = match value {
                    "left" => Float::Left,
                    "right" => Float::Right,
                    _ => Float::None,
                }
            }
            "clear" => self.clear = value != "none",
            "box-sizing" => self.border_box = value == "border-box",
            "overflow" | "overflow-y" => self.clips = value == "hidden",
            "border-collapse" => self.collapse = value == "collapse",
            "border-spacing" => {
                let mut each = words(value).into_iter().filter_map(points);
                self.cell_spacing = each.next().map(|across| (across, each.next().unwrap_or(across)));
            }

            "background" | "background-color" | "background-image" => self.fill(raw, &d.name),

            "margin" => {
                let words = words(value);
                let (top, right, bottom, left) = around(&words);
                self.auto_left = left == "auto";
                self.auto_right = right == "auto";
                self.margin = Sides {
                    top: points(top).unwrap_or(0.),
                    right: points(right).unwrap_or(0.),
                    bottom: points(bottom).unwrap_or(0.),
                    left: points(left).unwrap_or(0.),
                };
            }
            "margin-top" => self.margin.top = points(value).unwrap_or(0.),
            "margin-bottom" => self.margin.bottom = points(value).unwrap_or(0.),
            "margin-left" => {
                self.auto_left = value == "auto";
                self.margin.left = points(value).unwrap_or(0.);
            }
            "margin-right" => {
                self.auto_right = value == "auto";
                self.margin.right = points(value).unwrap_or(0.);
            }
            "padding" => {
                let words = words(value);
                let (top, right, bottom, left) = around(&words);
                let side = |v: &str| points(v).unwrap_or(0.).max(0.);
                self.padding =
                    Sides { top: side(top), right: side(right), bottom: side(bottom), left: side(left) };
            }
            "padding-top" => self.padding.top = points(value).unwrap_or(0.).max(0.),
            "padding-right" => self.padding.right = points(value).unwrap_or(0.).max(0.),
            "padding-bottom" => self.padding.bottom = points(value).unwrap_or(0.).max(0.),
            "padding-left" => self.padding.left = points(value).unwrap_or(0.).max(0.),

            "width" => self.width = extent(value, em, room).unwrap_or(self.width),
            "max-width" => self.max_width = extent(value, em, room).unwrap_or(self.max_width),
            "min-width" => self.min_width = extent(value, em, room).unwrap_or(self.min_width),
            "height" => self.height = extent(value, em, room).unwrap_or(self.height),
            "min-height" => self.min_height = points(value).unwrap_or(0.),
            "max-height" => {
                if points(value) == Some(0.) {
                    self.height = Length::Px(0.);
                }
            }
            "border-radius" => {
                // Of a box whose height nobody has worked out yet, half is
                // taken for a circle or a pill.
                self.radius = match length(words(value).first().copied().unwrap_or(""), em) {
                    Some(Length::Px(px)) => px,
                    Some(Length::Percent(p)) if p >= 20. => 999.,
                    _ => 0.,
                };
            }
            "border" => self.edges = [edge(value, em); 4],
            "border-top" => self.edges[0] = edge(value, em),
            "border-right" => self.edges[1] = edge(value, em),
            "border-bottom" => self.edges[2] = edge(value, em),
            "border-left" => self.edges[3] = edge(value, em),
            "border-color" | "border-width" | "border-style" => {
                let words = words(value);
                let (top, right, bottom, left) = around(&words);
                for (edge, value) in self.edges.iter_mut().zip([top, right, bottom, left]) {
                    edge.declare(&d.name[7..], value, em);
                }
            }
            name if name.starts_with("border-") => {
                let mut parts = name.splitn(3, '-').skip(1);
                let at = match parts.next() {
                    Some("top") => 0,
                    Some("right") => 1,
                    Some("bottom") => 2,
                    Some("left") => 3,
                    _ => return,
                };
                self.edges[at].declare(parts.next().unwrap_or(""), value, em);
            }

            "gap" | "column-gap" | "grid-gap" => {
                self.column_gap = words(value).last().and_then(|w| points(w)).unwrap_or(0.).max(0.);
            }
            "flex-direction" => self.flex_column = value.starts_with("column"),
            "justify-content" => {
                self.apart = value.starts_with("space");
                self.flex_across = Some(match value {
                    "center" => Align::Center,
                    "flex-end" | "end" | "right" => Align::End,
                    _ => Align::Start,
                });
            }
            "align-items" => {
                self.flex_down = match value {
                    "center" => Some(Align::Center),
                    "flex-end" | "end" => Some(Align::End),
                    _ => Some(Align::Start),
                }
            }
            _ => {}
        }
    }

    fn fill(&mut self, raw: &str, name: &str) {
        let lower = raw.to_ascii_lowercase();
        if name != "background-image" {
            // The shorthand sets all of it.
            if name == "background" {
                (self.gradient, self.picture, self.background) = (None, None, None);
            }
            match words(&lower).iter().find_map(|w| color(w)) {
                Some(color) => self.background = Some(color),
                None if matches!(lower.trim(), "none" | "transparent" | "inherit" | "initial") => {
                    self.background = None;
                }
                None => {}
            }
        }
        if name == "background-color" {
            return;
        }
        if let Some(at) = lower.find("linear-gradient(") {
            self.gradient = gradient(&lower[at + "linear-gradient(".len()..]);
        }
        if let Some(at) = lower.find("url(") {
            let address = &raw[at + 4..];
            let address = &address[..address.find(')').unwrap_or(address.len())];
            self.picture = parse_image_source(address.trim().trim_matches(['"', '\'']));
        }
        if lower.trim() == "none" {
            (self.gradient, self.picture) = (None, None);
        }
    }
}

/// `calc()` over lengths that are added and taken away, in what it is in,
/// which is `room` wide.
fn calc(value: &str, em: f32, room: f32) -> Option<Length> {
    let sum = value.trim().strip_prefix("calc(")?.strip_suffix(')')?;
    let (mut px, mut percent, mut sign) = (0., 0., 1.);
    for word in words(sum) {
        match word {
            "+" => sign = 1.,
            "-" => sign = -1.,
            _ => match length(word, em)? {
                Length::Px(n) => px += sign * n,
                Length::Percent(n) => percent += sign * n,
                Length::Auto => return None,
            },
        }
    }
    Some(if px == 0. { Length::Percent(percent.max(0.)) } else { Length::Px((px + room * percent / 100.).max(0.)) })
}

/// A width or a height; None, which changes nothing, for what is no length.
fn extent(value: &str, em: f32, room: f32) -> Option<Length> {
    match value {
        "auto" | "none" | "initial" | "unset" | "inherit" | "fit-content" | "max-content" | "min-content" => {
            Some(Length::Auto)
        }
        _ => length(value, em).or_else(|| calc(value, em, room)),
    }
}

/// The first and last colour of a gradient, and its angle.
fn gradient(text: &str) -> Option<(f32, Rgba, Rgba)> {
    let mut depth = 1;
    let end = text
        .char_indices()
        .find(|(_, c)| {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            depth == 0
        })
        .map_or(text.len(), |(at, _)| at);
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0, 0);
    let text = &text[..end];
    for (at, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());

    let angle = match *parts.first()? {
        "to top" => 0.,
        "to right" => 90.,
        "to left" => 270.,
        "to top right" | "to right top" => 45.,
        "to bottom right" | "to right bottom" => 135.,
        "to bottom left" | "to left bottom" => 225.,
        "to top left" | "to left top" => 315.,
        first => first.strip_suffix("deg").and_then(number).unwrap_or(180.),
    };
    let mut colors = parts.iter().filter_map(|part| words(part).first().and_then(|w| color(w)));
    let first = colors.next()?;
    Some((angle, first, colors.next_back().unwrap_or(first)))
}

/// A colour that can be seen.
fn color(value: &str) -> Option<Rgba> {
    let value = value.trim();
    let parsed = parse_color(value).or_else(|| {
        // `bgcolor="ffffff"`, which browsers take too.
        (value.len() == 6 && value.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| parse_color(&format!("#{value}")))?
    });
    parsed.filter(|c| c.a > 0)
}

fn down(value: &str) -> Option<Align> {
    match value.trim().to_ascii_lowercase().as_str() {
        "top" | "text-top" => Some(Align::Start),
        "middle" => Some(Align::Center),
        "bottom" | "baseline" | "text-bottom" => Some(Align::End),
        _ => None,
    }
}

impl Edge {
    /// One part of it: its `color`, `width` or `style`.
    fn declare(&mut self, part: &str, value: &str, em: f32) {
        match part {
            "color" => self.color = edge_color(value).or(self.color),
            "width" => self.width = edge_width(value, em).or(self.width),
            "style" => self.kind = edge_kind(value).unwrap_or(self.kind),
            _ => {}
        }
    }
}

/// `1px solid #ccc`, in any order.
fn edge(value: &str, em: f32) -> Edge {
    let mut edge = Edge::default();
    for word in words(value) {
        if let Some(kind) = edge_kind(word) {
            edge.kind = kind;
        } else if let Some(width) = edge_width(word, em) {
            edge.width = Some(width);
        } else {
            edge.color = edge_color(word).or(edge.color);
        }
    }
    edge
}

fn edge_kind(word: &str) -> Option<Option<bool>> {
    match word {
        "none" | "hidden" => Some(None),
        "solid" | "double" | "inset" | "outset" | "ridge" | "groove" => Some(Some(false)),
        "dashed" | "dotted" => Some(Some(true)),
        _ => None,
    }
}

fn edge_width(word: &str, em: f32) -> Option<f32> {
    match word {
        "thin" => Some(1.),
        "medium" => Some(3.),
        "thick" => Some(5.),
        word => match length(word, em) {
            Some(Length::Px(px)) => Some(px),
            _ => None,
        },
    }
}

/// A colour, or that there is none to see.
fn edge_color(word: &str) -> Option<Rgba> {
    if word == "transparent" { Some(Rgba { a: 0, ..BLACK }) } else { color(word).or_else(|| parse_color(word)) }
}

/// The one to four values of a shorthand: top, right, bottom, left.
fn around<'a>(words: &[&'a str]) -> (&'a str, &'a str, &'a str, &'a str) {
    match *words {
        [a] => (a, a, a, a),
        [a, b] => (a, b, a, b),
        [a, b, c] => (a, b, c, b),
        [a, b, c, d, ..] => (a, b, c, d),
        [] => ("0", "0", "0", "0"),
    }
}

pub(super) fn attribute_length(value: &str) -> Option<Length> {
    let value = value.trim();
    match value.strip_suffix('%') {
        Some(percent) => number(percent).map(Length::Percent),
        None => {
            let digits: String =
                value.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
            number(&digits).map(Length::Px)
        }
    }
}

fn length(value: &str, em: f32) -> Option<Length> {
    let value = value.trim();
    let unit = value.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'));
    let n = number(&value[..value.len() - unit.len()])?;
    Some(match unit {
        "px" | "" => Length::Px(n),
        "%" => Length::Percent(n),
        "pt" => Length::Px(n * 4. / 3.),
        "em" => Length::Px(n * em),
        "rem" => Length::Px(n * 16.),
        "ex" | "ch" => Length::Px(n * em / 2.),
        "pc" => Length::Px(n * 16.),
        "in" => Length::Px(n * 96.),
        "cm" => Length::Px(n * 37.8),
        "mm" => Length::Px(n * 3.78),
        "vw" => Length::Percent(n),
        _ => return None,
    })
}

/// The first face named that the reader's machine has, by the name it goes by
/// there.
fn family(names: &str) -> Option<Family> {
    names.split(',').find_map(|name| {
        let name = name.trim().trim_matches(['"', '\'']).trim().to_ascii_lowercase();
        Some(match name.as_str() {
            "arial" | "helvetica" | "helvetica neue" | "helveticaneue" | "sans-serif" | "liberation sans" => {
                Family::Sans
            }
            "times" | "times new roman" | "serif" | "cambria" => Family::Serif,
            "georgia" => Family::Georgia,
            "verdana" => Family::Verdana,
            "tahoma" | "geneva" => Family::Tahoma,
            "trebuchet ms" => Family::Trebuchet,
            "segoe ui" | "system-ui" | "segoe ui light" | "segoe ui semibold" => Family::Segoe,
            "calibri" => Family::Calibri,
            "courier" | "courier new" | "lucida console" => Family::Mono,
            "consolas" | "monospace" => Family::Consolas,
            _ => return None,
        })
    })
}
