//! A letter laid out as its sender designed it.
//!
//! [`crate::html::html_to_blocks`] keeps what a letter says; this keeps what
//! it looks like: columns, fills, padding, buttons, sizes and alignment, read
//! from the letter's own rules the way a browser reads them. What comes out is
//! a tree of boxes the reader draws with the same native views as the rest of
//! the window. No browser is involved: nothing in here can run, and nothing is
//! fetched.
//!
//! Measures are CSS pixels, which are the window's points.

mod build;
mod css;
mod dom;
mod style;

pub use build::{LINK, page};
pub use style::Family;

use crate::html::{ImageSource, Rgba};

/// The size text has in a letter that asks for none: Gmail's.
pub const TEXT_SIZE: f32 = 13.;

/// A letter ready to be drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    /// What the sender drew the whole letter on.
    pub background: Option<Rgba>,
    /// The letter has a look of its own (fills, columns, pictures), which was
    /// made for white paper. One without is words, and reads best in the
    /// window's own colours.
    pub designed: bool,
    /// Between the letter and the edge of what it is drawn on.
    pub margin: Sides,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Box(Box<Block>),
    Text(Text),
    Image(Box<Picture>),
    /// Side by side, going on to the next line where there is no room:
    /// pictures and buttons among words, and columns made without a table.
    Line(Line),
    Grid(Box<Grid>),
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sides {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Sides {
    pub fn all(n: f32) -> Self {
        Self { top: n, right: n, bottom: n, left: n }
    }

    pub fn across(&self) -> f32 {
        self.left + self.right
    }

    pub fn down(&self) -> f32 {
        self.top + self.bottom
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Length {
    #[default]
    Auto,
    Px(f32),
    /// Of what it is in, 0 to 100.
    Percent(f32),
}

/// Where something narrower than what it is in goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Place {
    /// As wide as what it is in.
    #[default]
    Fill,
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    pub width: f32,
    pub color: Rgba,
    pub dashed: bool,
}

/// How a box looks and how large it is, its border and padding included.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub margin: Sides,
    pub padding: Sides,
    pub background: Option<Rgba>,
    /// A fill that goes from one colour to another, and its angle in CSS's
    /// degrees.
    pub gradient: Option<(f32, Rgba, Rgba)>,
    pub picture: Option<ImageSource>,
    /// Top, right, bottom, left.
    pub borders: [Option<Border>; 4],
    pub radius: f32,
    pub width: Length,
    pub max_width: Length,
    pub min_width: Length,
    pub min_height: f32,
    pub place: Place,
    pub link: Option<String>,
}

impl Frame {
    /// Whether there is anything to see of it.
    pub fn is_painted(&self) -> bool {
        self.background.is_some()
            || self.gradient.is_some()
            || self.picture.is_some()
            || self.borders.iter().any(Option::is_some)
    }

    /// Whether what is in it would look the same without it.
    fn is_plain(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Block {
    pub frame: Frame,
    /// A list's mark, drawn before the first line.
    pub marker: Option<(String, Run)>,
    pub children: Vec<Node>,
    /// Where the children go in a box higher than they are.
    pub down: Align,
}

/// Words that wrap together.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Text {
    pub runs: Vec<Run>,
    pub align: Align,
    pub line_height: f32,
    pub no_wrap: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    /// None for the size of a letter that asks for none.
    pub size: Option<f32>,
    pub weight: u16,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: Option<Rgba>,
    pub background: Option<Rgba>,
    pub family: Option<Family>,
    pub spacing: f32,
    pub link: Option<String>,
    /// A picture as tall as the words, in place of the text.
    pub picture: Option<Box<Picture>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub source: ImageSource,
    pub alt: String,
    pub width: Length,
    pub max_width: Length,
    pub height: Option<f32>,
    /// Its width and height as the tag has them, for the place it takes until
    /// it is here.
    pub told: Option<(f32, f32)>,
    pub margin: Sides,
    pub radius: f32,
    pub border: Option<Border>,
    pub place: Place,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    pub items: Vec<Node>,
    pub align: Align,
    /// How items of unequal height line up.
    pub down: Align,
    /// The first and the last go to the two sides.
    pub apart: bool,
    /// Between the items.
    pub gap: f32,
    pub wrap: bool,
}

/// How wide a column is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Track {
    /// By what is in it.
    Auto,
    Px(f32),
    /// Of the table.
    Percent(f32),
    /// Its part of what there is.
    Share(f32),
    /// What the others leave, and never less than what is in it.
    Rest,
}

/// A table with more than one column.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Grid {
    pub frame: Frame,
    pub columns: Vec<Track>,
    pub cells: Vec<Cell>,
    /// Between the cells, and around them.
    pub gap: f32,
    /// The same, one row under another.
    pub down: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cell {
    pub row: u16,
    pub column: u16,
    pub rows: u16,
    pub columns: u16,
    pub block: Block,
}

impl Page {
    /// The pictures that are on the senders' servers, each once.
    pub fn remote_images(&self) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        self.each_image(&mut |source| {
            if let ImageSource::Remote(url) = source
                && !found.contains(url)
            {
                found.push(url.clone());
            }
        });
        found
    }

    /// Every picture's source, in the order they are in.
    pub fn each_image<'a>(&'a self, f: &mut dyn FnMut(&'a ImageSource)) {
        fn frame<'a>(frame: &'a Frame, f: &mut dyn FnMut(&'a ImageSource)) {
            if let Some(source) = &frame.picture {
                f(source);
            }
        }
        fn walk<'a>(nodes: &'a [Node], f: &mut dyn FnMut(&'a ImageSource)) {
            for node in nodes {
                match node {
                    Node::Box(block) => {
                        frame(&block.frame, f);
                        walk(&block.children, f);
                    }
                    Node::Text(text) => {
                        text.runs.iter().filter_map(|r| r.picture.as_ref()).for_each(|p| f(&p.source));
                    }
                    Node::Image(picture) => f(&picture.source),
                    Node::Line(line) => walk(&line.items, f),
                    Node::Grid(grid) => {
                        frame(&grid.frame, f);
                        for cell in &grid.cells {
                            frame(&cell.block.frame, f);
                            walk(&cell.block.children, f);
                        }
                    }
                }
            }
        }
        walk(&self.nodes, f);
    }
}

#[cfg(test)]
mod tests;
