//! A letter's markup as a tree.
//!
//! As forgiving as a browser about what mail gets wrong: tags left open,
//! closed twice, or closed in the wrong order.

use crate::html::{attributes, decode_entities, find_sub, find_sub_ci, is_void};

#[derive(Debug, Default)]
pub(super) struct Element {
    pub name: String,
    pub attrs: Vec<(String, Option<String>)>,
    pub children: Vec<Content>,
}

#[derive(Debug)]
pub(super) enum Content {
    Element(Element),
    Text(String),
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.as_deref())
    }

    pub fn has(&self, name: &str) -> bool {
        self.attrs.iter().any(|(n, _)| n == name)
    }
}

/// How deep elements go inside each other. What is deeper is put at this
/// depth, so that a letter made to be deep cannot exhaust the stack.
const MAX_DEPTH: usize = 160;

/// Elements with nothing in them for a reader, left out with their content.
fn is_dropped(name: &str) -> bool {
    matches!(
        name,
        "script" | "title" | "template" | "noscript" | "iframe" | "object" | "embed" | "applet"
            | "svg" | "math" | "select" | "textarea" | "canvas" | "audio" | "video" | "map" | "xml"
    )
}

/// Elements whose tags alone are left out.
fn is_ignored(name: &str) -> bool {
    matches!(name, "html" | "head" | "form" | "meta" | "link" | "base" | "input" | "param" | "source")
        || name.contains(':')
}

/// What an opening `name` closes when it is found still open.
fn closes(name: &str) -> (&'static [&'static str], &'static [&'static str]) {
    const CELL: &[&str] = &["td", "th"];
    match name {
        "li" => (&["li"], &["ul", "ol", "table", "td", "th"]),
        "dt" | "dd" => (&["dt", "dd"], &["dl", "table", "td", "th"]),
        "td" | "th" => (CELL, &["table", "tr"]),
        "tr" => (&["tr"], &["table"]),
        "tbody" | "thead" | "tfoot" => (&["tbody", "thead", "tfoot"], &["table"]),
        "p" | "div" | "table" | "ul" | "ol" | "dl" | "blockquote" | "pre" | "hr" | "center"
        | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section" | "article" | "header" | "footer"
        | "main" | "aside" | "nav" | "address" | "figure" => {
            (&["p"], &["table", "td", "th", "div", "li", "blockquote"])
        }
        _ => (&[], &[]),
    }
}

/// The letter's tree, and the text of its `<style>`s in order.
pub(super) fn parse(html: &str) -> (Element, Vec<String>) {
    let bytes = html.as_bytes();
    let mut styles = Vec::new();
    let mut open: Vec<Element> = vec![Element { name: "body".into(), ..Element::default() }];
    let mut pos = 0;

    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            let end = bytes[pos..].iter().position(|&b| b == b'<').map_or(bytes.len(), |n| pos + n);
            text(&mut open, &html[pos..end]);
            pos = end;
            continue;
        }
        let rest = &bytes[pos..];
        if rest.starts_with(b"<!--") {
            pos += find_sub(&rest[4..], b"-->").map_or(rest.len(), |n| n + 7);
            continue;
        }
        if rest.starts_with(b"<!") || rest.starts_with(b"<?") {
            pos += rest.iter().position(|&b| b == b'>').map_or(rest.len(), |n| n + 1);
            continue;
        }
        let closing = rest.get(1) == Some(&b'/');
        let from = pos + 1 + usize::from(closing);
        if !bytes.get(from).is_some_and(u8::is_ascii_alphabetic) {
            text(&mut open, "<");
            pos += 1;
            continue;
        }
        let Some(end) = tag_end(bytes, from) else { break };
        let inner = &html[from..end];
        pos = end + 1;

        let name: String = inner
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '/')
            .flat_map(char::to_lowercase)
            .collect();
        if name == "body" {
            // One body, with what each says of it.
            if !closing {
                let more = attributes(inner);
                open[0].attrs.extend(more);
            }
            continue;
        }
        if is_ignored(&name) {
            continue;
        }

        if closing {
            close(&mut open, &name);
            continue;
        }
        if name == "style" || is_dropped(&name) {
            let end_tag = format!("</{name}");
            let remaining = &bytes[pos..];
            let length = find_sub_ci(remaining, end_tag.as_bytes()).unwrap_or(remaining.len());
            if name == "style" {
                styles.push(String::from_utf8_lossy(&remaining[..length]).into_owned());
            }
            let after = &remaining[length..];
            pos += length + after.iter().position(|&b| b == b'>').map_or(after.len(), |n| n + 1);
            continue;
        }

        // A table in a table and in no cell of it: a browser ends the first.
        if name == "table"
            && let Some(top) = open.last()
            && matches!(top.name.as_str(), "table" | "tbody" | "thead" | "tfoot" | "tr")
            && let Some(at) = open.iter().rposition(|e| e.name == "table")
        {
            pop_to(&mut open, at);
        }

        let (closed, within) = closes(&name);
        if let Some(at) = open
            .iter()
            .rposition(|e| closed.contains(&e.name.as_str()) || within.contains(&e.name.as_str()))
            && closed.contains(&open[at].name.as_str())
        {
            pop_to(&mut open, at);
        }

        let element = Element { attrs: attributes(inner), name, children: Vec::new() };
        if is_void(&element.name) || inner.trim_end().ends_with('/') && element.name.starts_with("o:") {
            add(&mut open, Content::Element(element));
        } else if open.len() < MAX_DEPTH {
            open.push(element);
        }
    }

    pop_to(&mut open, 1);
    (open.pop().unwrap_or_default(), styles)
}

/// Where the tag from `from` ends: a `>` that is not in a quoted value.
fn tag_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut quote = None;
    let mut after_equals = false;
    for (at, &b) in bytes.iter().enumerate().skip(from) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if after_equals && matches!(b, b'"' | b'\'') => quote = Some(b),
            None if b == b'>' => return Some(at),
            None => {}
        }
        if !b.is_ascii_whitespace() {
            after_equals = b == b'=' && quote.is_none();
        }
    }
    // A quote never closed: the tag ends at the first `>` after all.
    bytes[from..].iter().position(|&b| b == b'>').map(|n| from + n)
}

/// `&nbsp;` as the character it is. [`decode_entities`] makes a plain space of
/// it, but a paragraph of nothing else is how mail leaves a line empty.
fn with_hard_spaces(raw: &str) -> String {
    let mut out = raw.to_string();
    for name in ["&nbsp;", "&#160;", "&#xa0;", "&#xA0;", "&nbsp"] {
        if out.contains(name) {
            out = out.replace(name, "\u{a0}");
        }
    }
    out
}

fn text(open: &mut [Element], raw: &str) {
    let decoded = if raw.contains('&') { decode_entities(&with_hard_spaces(raw)) } else { decode_entities(raw) };
    let Some(parent) = open.last_mut() else { return };
    // Between the parts of a table there is only the markup's own spacing.
    if matches!(parent.name.as_str(), "table" | "tbody" | "thead" | "tfoot" | "tr")
        && decoded.trim().is_empty()
    {
        return;
    }
    match parent.children.last_mut() {
        Some(Content::Text(last)) => last.push_str(&decoded),
        _ => parent.children.push(Content::Text(decoded)),
    }
}

fn add(open: &mut [Element], content: Content) {
    if let Some(parent) = open.last_mut() {
        parent.children.push(content);
    }
}

fn close(open: &mut Vec<Element>, name: &str) {
    let part_of_table = matches!(name, "table" | "tr" | "td" | "th" | "tbody" | "thead" | "tfoot");
    for at in (1..open.len()).rev() {
        if open[at].name == name {
            pop_to(open, at);
            return;
        }
        // `</div>` in a cell does not close a `<div>` the table is in.
        let wall = if part_of_table { open[at].name == "table" } else {
            matches!(open[at].name.as_str(), "td" | "th" | "table")
        };
        if wall {
            return;
        }
    }
}

/// Closes the elements from `at` on.
fn pop_to(open: &mut Vec<Element>, at: usize) {
    while open.len() > at.max(1) {
        let Some(done) = open.pop() else { return };
        add(open, Content::Element(done));
    }
}
