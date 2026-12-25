//! The part of CSS mail is written in: rules by tag, class and id, and the
//! values the page is laid out with.
//!
//! Selectors with a pseudo-class (other than `:link`), an attribute or a
//! sibling other than the one before in them are left out, with the rest of their rule kept: they are for hovering, for phones
//! and for tricks aimed at one mail program.

use std::collections::HashMap;
use std::rc::Rc;

use super::dom::{Content, Element};

/// How wide a page `@media` is asked about: a letter in a reading pane, which
/// is wider than the phones those rules are written for.
const MEDIA_WIDTH: f32 = 800.;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Debug, Default, Clone)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    /// `:link`: only where it leads somewhere.
    link: bool,
}

/// What a part of a selector is to the part after it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Joint {
    Around,
    Parent,
    /// `a + b`: right before it, in the same parent.
    Before,
}

#[derive(Debug, Clone)]
struct Selector {
    /// The element itself first, then what it is inside of or comes after.
    parts: Vec<(Compound, Joint)>,
    weight: u32,
}

struct Rule {
    selector: Selector,
    order: usize,
    declarations: Rc<Vec<Declaration>>,
}

/// The rules of a letter, found by the last part of their selector.
#[derive(Default)]
pub(super) struct Sheet {
    rules: Vec<Rule>,
    by_class: HashMap<String, Vec<usize>>,
    by_id: HashMap<String, Vec<usize>>,
    by_tag: HashMap<String, Vec<usize>>,
    everywhere: Vec<usize>,
}

/// A letter with more rules than this is not laid out by them.
const MAX_RULES: usize = 4000;

impl Sheet {
    pub fn add(&mut self, css: &str) {
        let css = without_comments(css);
        self.block(&css, 0);
    }

    fn block(&mut self, css: &str, depth: u8) {
        let mut rest = css;
        while let Some(open) = rest.find(['{', ';']) {
            let head = rest[..open].trim();
            if rest.as_bytes()[open] == b';' {
                // `@import …;`, or a stray semicolon.
                rest = &rest[open + 1..];
                continue;
            }
            let body_end = matching_brace(&rest[open..]).map_or(rest.len(), |end| open + end);
            let body = &rest[(open + 1).min(body_end)..body_end];
            rest = rest.get(body_end + 1..).unwrap_or("");

            let head = head.trim_start_matches('}').trim();
            if let Some(query) = strip_prefix_ci(head, "@media") {
                if depth < 4 && media_applies(query) {
                    self.block(body, depth + 1);
                }
                continue;
            }
            if head.starts_with('@') || self.rules.len() >= MAX_RULES {
                continue;
            }
            let declarations = Rc::new(declarations(body));
            if declarations.is_empty() {
                continue;
            }
            for selector in head.split(',').filter_map(selector) {
                self.insert(selector, declarations.clone());
            }
        }
    }

    fn insert(&mut self, selector: Selector, declarations: Rc<Vec<Declaration>>) {
        let at = self.rules.len();
        let last = &selector.parts[0].0;
        let place = match (&last.id, last.classes.first(), &last.tag) {
            (Some(id), ..) => self.by_id.entry(id.clone()).or_default(),
            (_, Some(class), _) => self.by_class.entry(class.clone()).or_default(),
            (_, _, Some(tag)) => self.by_tag.entry(tag.clone()).or_default(),
            _ => &mut self.everywhere,
        };
        place.push(at);
        self.rules.push(Rule { selector, order: at, declarations });
    }

    /// The declarations for `element`, weakest first, its own `style` among
    /// them. `inside` is what it is in, outermost first.
    pub fn declarations(&self, element: &Element, inside: &[&Element]) -> Vec<Declaration> {
        let mut found: Vec<(u32, usize)> = Vec::new();
        let classes: Vec<&str> =
            element.attr("class").unwrap_or("").split_ascii_whitespace().collect();
        let mut look = |list: Option<&Vec<usize>>| {
            for &at in list.into_iter().flatten() {
                let rule = &self.rules[at];
                if matches(&rule.selector, element, inside) {
                    found.push((rule.selector.weight, rule.order));
                }
            }
        };
        look(Some(&self.everywhere));
        look(self.by_tag.get(element.name.as_str()));
        for class in &classes {
            look(self.by_class.get(*class));
        }
        if let Some(id) = element.attr("id") {
            look(self.by_id.get(id));
        }
        found.sort_unstable();
        found.dedup();

        let mut out: Vec<Declaration> = Vec::new();
        for (_, at) in found {
            out.extend(self.rules[at].declarations.iter().cloned());
        }
        if let Some(style) = element.attr("style") {
            out.extend(self::declarations(style));
        }
        // Stable, so the order among equals stays.
        out.sort_by_key(|d| d.important);
        out
    }
}

fn matches(selector: &Selector, element: &Element, inside: &[&Element]) -> bool {
    let mut parts = selector.parts.iter();
    let Some((own, _)) = parts.next() else { return false };
    if !own.fits(element) {
        return false;
    }
    let mut at = inside.len();
    let mut current = element;
    for (part, joint) in parts {
        if *joint == Joint::Before {
            let Some(before) = at.checked_sub(1).and_then(|p| before(inside[p], current)) else { return false };
            if !part.fits(before) {
                return false;
            }
            current = before;
            continue;
        }
        loop {
            if at == 0 {
                return false;
            }
            at -= 1;
            if part.fits(inside[at]) {
                current = inside[at];
                break;
            }
            if *joint == Joint::Parent {
                return false;
            }
        }
    }
    true
}

/// The element right before `element` in `parent`.
fn before<'a>(parent: &'a Element, element: &Element) -> Option<&'a Element> {
    let mut last = None;
    for child in &parent.children {
        let Content::Element(child) = child else { continue };
        if std::ptr::eq(child, element) {
            return last;
        }
        last = Some(child);
    }
    None
}

impl Compound {
    fn fits(&self, element: &Element) -> bool {
        self.tag.as_ref().is_none_or(|tag| *tag == element.name)
            && (!self.link || element.has("href"))
            && self.id.as_ref().is_none_or(|id| element.attr("id") == Some(id))
            && (self.classes.is_empty() || {
                let own = element.attr("class").unwrap_or("");
                self.classes.iter().all(|c| own.split_ascii_whitespace().any(|o| o == c))
            })
    }
}

fn selector(text: &str) -> Option<Selector> {
    let text = text.trim().replace(":link", "\u{1}");
    if text.is_empty() || text.contains(['[', ':', '~', '(', '@']) || text.contains("\u{1}.") {
        return None;
    }
    let mut parts: Vec<(Compound, Joint)> = Vec::new();
    let mut weight = 0;
    let mut joint = Joint::Around;
    for word in text.replace('>', " > ").replace('+', " + ").split_ascii_whitespace() {
        match word {
            ">" => joint = Joint::Parent,
            "+" => joint = Joint::Before,
            _ => {}
        }
        if matches!(word, ">" | "+") {
            continue;
        }
        let mut compound = Compound::default();
        let word = match word.strip_suffix('\u{1}') {
            Some(word) => {
                compound.link = true;
                weight += 1 << 10;
                if word.is_empty() { "*" } else { word }
            }
            None => word,
        };
        let mut start = 0;
        let bytes = word.as_bytes();
        for end in 1..=bytes.len() {
            if end < bytes.len() && !matches!(bytes[end], b'.' | b'#') {
                continue;
            }
            let piece = &word[start..end];
            match bytes[start] {
                b'.' => {
                    compound.classes.push(piece[1..].to_string());
                    weight += 1 << 10;
                }
                b'#' => {
                    compound.id = Some(piece[1..].to_string());
                    weight += 1 << 20;
                }
                b'*' => {}
                _ => {
                    compound.tag = Some(piece.to_ascii_lowercase());
                    weight += 1;
                }
            }
            start = end;
        }
        // What the one before is to this one is asked when going outwards, so
        // it goes with the outer of the two.
        if let Some(outer) = parts.last_mut() {
            outer.1 = joint;
        }
        parts.push((compound, Joint::Around));
        joint = Joint::Around;
    }
    parts.reverse();
    (!parts.is_empty()).then_some(Selector { parts, weight })
}

fn media_applies(query: &str) -> bool {
    query.split(',').any(|query| {
        let query = query.trim().to_ascii_lowercase();
        if query.contains("print") || query.contains("prefers-color-scheme") || query.starts_with("not") {
            return false;
        }
        query.split('(').skip(1).all(|part| {
            let part = part.split(')').next().unwrap_or("");
            let Some((name, value)) = part.split_once(':') else {
                // `(hover)`, and vendors' own.
                return false;
            };
            let Some(size) = number(value.trim().trim_end_matches(|c: char| c.is_ascii_alphabetic()))
            else {
                return false;
            };
            // An `em` is sixteen points here, as nothing has set another.
            let size = if value.trim().ends_with("em") { size * 16. } else { size };
            match name.trim() {
                "max-width" | "max-device-width" => size >= MEDIA_WIDTH,
                "min-width" | "min-device-width" => size <= MEDIA_WIDTH,
                _ => false,
            }
        })
    })
}

/// Splits `a: b; c: d`, leaving alone the semicolons and colons in a quoted
/// word or in brackets, which is where a `data:` address has them.
pub(super) fn declarations(css: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    let mut push = |text: &str| {
        let Some((name, value)) = text.split_once(':') else { return };
        let name = name.trim().to_ascii_lowercase();
        let mut value = value.trim();
        let mut important = false;
        if let Some(at) = value.rfind('!')
            && value[at + 1..].trim().eq_ignore_ascii_case("important")
        {
            value = value[..at].trim_end();
            important = true;
        }
        if !name.is_empty() && !value.is_empty() {
            out.push(Declaration { name, value: value.to_string(), important });
        }
    };
    let (mut start, mut quote, mut depth) = (0, None, 0u32);
    for (at, c) in css.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            (None, ';') if depth == 0 => {
                push(&css[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    push(&css[start..]);
    out
}

/// The words of a value, with what is in brackets kept in one piece.
pub(super) fn words(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut depth) = (0, 0u32);
    for (at, c) in value.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if c.is_whitespace() && depth == 0 => {
                out.push(&value[start..at]);
                start = at + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&value[start..]);
    out.retain(|w| !w.trim().is_empty());
    out
}

pub(super) fn number(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|n| n.is_finite())
}

fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        rest = rest[at + 2..].find("*/").map_or("", |end| &rest[at + 2 + end + 2..]);
    }
    out.push_str(rest);
    out.replace("<!--", " ").replace("-->", " ")
}

/// Where the brace `text` starts with is closed.
fn matching_brace(text: &str) -> Option<usize> {
    let mut depth = 0;
    for (at, b) in text.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}
