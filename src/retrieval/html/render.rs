//! Walks the parsed tree and lays out blocks, lists and wrapped lines.

use super::dom::{Kind, Node, ROOT};
use crate::js::number;

const WIDTH: i64 = 80;
const MIN_WIDTH: i64 = 20;

/// `None` when a list index has no representation in the requested numbering.
pub fn render(nodes: &[Node], max_depth: usize) -> Option<String> {
    let mut bodies = Vec::new();
    find_bodies(nodes, &nodes[ROOT].children, max_depth, &mut bodies);
    let roots = if bodies.is_empty() { &nodes[ROOT].children } else { &bodies };
    let mut renderer = Renderer { nodes, blocks: vec![Block::new(1, WIDTH, false)], transforms: Vec::new() };
    renderer.walk(roots, Some(max_depth))?;
    renderer.blocks.pop().map(Block::into_text)
}

fn find_bodies(nodes: &[Node], children: &[usize], depth: usize, found: &mut Vec<usize>) {
    for &id in children {
        if !matches!(nodes[id].kind, Kind::Tag) {
            continue;
        }
        if nodes[id].name == "body" {
            found.push(id);
        } else if depth > 0 {
            find_bodies(nodes, &nodes[id].children, depth - 1, found);
        }
    }
}

/// JavaScript measures strings in UTF-16 units, and so does the 80 column limit.
fn width(text: &str) -> i64 {
    text.encode_utf16().count() as i64
}
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{c}' | '\u{200b}')
}

struct Word {
    text: String,
    width: i64,
}

/// Fills lines with words up to a width.
struct Lines {
    done: Vec<String>,
    words: Vec<Word>,
    max: i64,
    available: i64,
    stashed_space: bool,
    may_break: bool,
}

impl Lines {
    fn new(max: i64) -> Self {
        Lines { done: Vec::new(), words: Vec::new(), max, available: max, stashed_space: false, may_break: false }
    }
    fn put(&mut self, text: String, width: i64) {
        self.available -= width + i64::from(!self.words.is_empty());
        self.words.push(Word { text, width });
    }
    fn push(&mut self, text: String, width: i64) {
        if self.available <= 0 {
            self.start_line();
        }
        if width + i64::from(!self.words.is_empty()) <= self.available {
            return self.put(text, width);
        }
        for part in split_long(text, self.max) {
            if !self.words.is_empty() {
                self.start_line();
            }
            let width = self::width(&part);
            self.put(part, width);
        }
    }
    /// Continues the previous word: no space separated them in the source.
    fn join(&mut self, text: String) {
        let width = width(&text);
        if self.may_break && width > self.available {
            self.push(text, width);
            self.may_break = false;
            return;
        }
        match self.words.pop() {
            Some(mut last) => {
                self.available += last.width + i64::from(!self.words.is_empty());
                last.text.push_str(&text);
                self.push(last.text, last.width + width);
            }
            None => self.push(text, width),
        }
    }
    fn start_line(&mut self) {
        let words: Vec<_> = self.words.drain(..).map(|word| word.text).collect();
        self.done.push(words.join(" "));
        self.available = self.max;
    }
    /// Takes the text laid out so far.
    fn take(&mut self) -> String {
        if self.done.is_empty() && self.words.is_empty() {
            return String::new();
        }
        self.start_line();
        std::mem::take(&mut self.done).join("\n")
    }
    fn add(&mut self, text: &str, mut transform: impl FnMut(&str) -> String) {
        let mut separate = self.stashed_space || text.starts_with(is_space);
        let mut any = false;
        for word in text.split(is_space).filter(|word| !word.is_empty()) {
            let word = transform(word);
            if separate {
                let width = width(&word);
                self.push(word, width);
            } else {
                self.join(word);
            }
            separate = true;
            any = true;
        }
        self.stashed_space = (self.stashed_space && !any) || text.ends_with(is_space);
    }
}

/// The original is configured without wrap characters and then searches for the string
/// "undefined"; words longer than a line are split after its first letter.
fn split_long(mut word: String, max: i64) -> Vec<String> {
    let mut parts = Vec::new();
    while width(&word) > max {
        let mut units = 0;
        let line_end = word.char_indices().find(|(_, c)| {
            units += c.len_utf16() as i64;
            units > max
        });
        let line = &word[..line_end.map_or(word.len(), |(at, _)| at)];
        let Some(at) = line.rfind("undefined") else { break };
        let rest = word.split_off(at + 1);
        parts.push(std::mem::replace(&mut word, rest));
    }
    parts.push(word);
    parts
}

struct Block {
    leading: usize,
    /// Finished text; `lines` holds what is still being laid out.
    text: String,
    lines: Lines,
    /// Line breaks owed before any further text.
    stashed: usize,
    pre: bool,
}

impl Block {
    fn new(leading: usize, max: i64, pre: bool) -> Self {
        Block { leading, text: String::new(), lines: Lines::new(max), stashed: 0, pre }
    }
    fn into_text(mut self) -> String {
        self.text.push_str(&self.lines.take());
        self.text
    }
    fn append(&mut self, text: &str, leading: usize, trailing: usize) {
        let laid_out = self.lines.take();
        self.text.push_str(&laid_out);
        let breaks = self.stashed.max(leading);
        if self.text.is_empty() {
            self.leading = breaks;
        } else {
            self.text.extend(std::iter::repeat_n('\n', breaks));
        }
        self.text.push_str(text);
        self.stashed = trailing;
    }
}

enum Transform {
    Uppercase,
    /// Records whether a link had any text of its own.
    Seen(bool),
}

struct Renderer<'a> {
    nodes: &'a [Node],
    blocks: Vec<Block>,
    transforms: Vec<Transform>,
}

impl Renderer<'_> {
    fn top(&mut self) -> &mut Block {
        self.blocks.last_mut().expect("the root block stays open")
    }
    fn open(&mut self, leading: usize, reserved: i64, pre: bool) {
        let (max, inherited) = (self.top().lines.max, self.top().pre);
        self.blocks.push(Block::new(leading, (max - reserved).max(MIN_WIDTH), pre || inherited));
    }
    fn close(&mut self, trailing: usize, transform: impl FnOnce(String) -> String) {
        let Some(block) = self.blocks.pop() else { return };
        let (leading, trailing) = (block.leading, trailing.max(block.stashed));
        let text = transform(block.into_text());
        self.top().append(&text, leading, trailing);
    }
    fn inline(&mut self, text: &str, transformed: bool) {
        let Some(block) = self.blocks.last_mut() else { return };
        if block.pre {
            block.text.push_str(text);
            return;
        }
        if text.is_empty() || (block.stashed > 0 && text.chars().all(is_space)) {
            return;
        }
        for _ in 0..block.stashed {
            block.lines.start_line();
        }
        block.stashed = 0;
        let transforms = &mut self.transforms;
        block.lines.add(text, |word| {
            let mut word = word.to_owned();
            if transformed {
                for transform in transforms.iter_mut().rev() {
                    match transform {
                        Transform::Uppercase => word = word.to_uppercase(),
                        Transform::Seen(seen) => *seen = true,
                    }
                }
            }
            word
        });
    }

    /// `depth` is how many further levels may be entered; beyond them an ellipsis stands in.
    fn walk(&mut self, children: &[usize], depth: Option<usize>) -> Option<()> {
        let Some(depth) = depth else {
            self.inline("...", true);
            return Some(());
        };
        let nodes = self.nodes;
        for &id in children {
            match &nodes[id].kind {
                Kind::Text(text) => self.inline(text, true),
                Kind::Tag => self.tag(&nodes[id], depth.checked_sub(1))?,
                Kind::Hidden => {}
            }
        }
        Some(())
    }
    fn block(&mut self, node: &Node, depth: Option<usize>, breaks: usize) -> Option<()> {
        self.open(breaks, 0, false);
        self.walk(&node.children, depth)?;
        self.close(breaks, |text| text);
        Some(())
    }
    fn tag(&mut self, node: &Node, depth: Option<usize>) -> Option<()> {
        match node.name.as_str() {
            "article" | "aside" | "div" | "footer" | "form" | "header" | "main" | "nav" | "section" => {
                self.block(node, depth, 1)
            }
            "p" | "table" => self.block(node, depth, 2),
            "br" => {
                let block = self.top();
                if block.pre {
                    block.text.push('\n');
                } else {
                    block.lines.start_line();
                }
                Some(())
            }
            "wbr" => {
                self.top().lines.may_break = true;
                Some(())
            }
            "hr" => {
                self.open(2, 0, false);
                self.inline(&"-".repeat(WIDTH as usize), true);
                self.close(2, |text| text);
                Some(())
            }
            "pre" => {
                self.open(2, 0, true);
                self.walk(&node.children, depth)?;
                self.close(2, |text| text);
                Some(())
            }
            "blockquote" => {
                self.open(2, 2, false);
                self.walk(&node.children, depth)?;
                self.close(2, |text| {
                    text.trim_matches('\n').split('\n').map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n")
                });
                Some(())
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.open(if node.name.as_bytes()[1] <= b'3' { 3 } else { 2 }, 0, false);
                self.transforms.push(Transform::Uppercase);
                self.walk(&node.children, depth)?;
                self.transforms.pop();
                self.close(2, |text| text);
                Some(())
            }
            "img" => {
                let attribute = |name: &str| node.attributes.get(name).map_or("", String::as_str);
                let text = match (attribute("alt"), attribute("src")) {
                    (alt, "") => alt.to_owned(),
                    ("", src) => format!("[{src}]"),
                    (alt, src) => format!("{alt} [{src}]"),
                };
                self.inline(&text, false);
                Some(())
            }
            "a" => self.link(node, depth),
            "ul" => self.list(node, depth, |_| Some(" * ".to_owned())),
            "ol" => {
                let attribute = |name: &str| node.attributes.get(name).filter(|value| !value.is_empty());
                let start = attribute("start").map_or(1.0, |value| number::parse(value));
                let numbering = node.attributes.get("type").cloned().unwrap_or_default();
                self.list(node, depth, |index| Some(format!(" {}. ", number(start + index as f64, &numbering)?)))
            }
            _ => self.walk(&node.children, depth),
        }
    }
    fn link(&mut self, node: &Node, depth: Option<usize>) -> Option<()> {
        let href = node.attributes.get("href").map_or("", String::as_str);
        let href = href.strip_prefix("mailto:").unwrap_or(href);
        if href.is_empty() || href.starts_with('#') {
            return self.walk(&node.children, depth);
        }
        self.transforms.push(Transform::Seen(false));
        self.walk(&node.children, depth)?;
        let has_text = matches!(self.transforms.pop(), Some(Transform::Seen(true)));
        self.inline(&if has_text { format!(" [{href}]") } else { href.to_owned() }, false);
        Some(())
    }
    fn list(&mut self, node: &Node, depth: Option<usize>, prefix: impl Fn(usize) -> Option<String>) -> Option<()> {
        let nodes = self.nodes;
        let nested = nodes[node.parent].name == "li";
        let mut index = 0;
        let mut items = Vec::new();
        for &child in &node.children {
            if matches!(&nodes[child].kind, Kind::Text(text) if text.chars().all(number::is_space)) {
                continue;
            }
            let mut mark = String::new();
            if nodes[child].name == "li" {
                mark = prefix(index)?;
                index += 1;
                if nested {
                    mark = mark.trim_start_matches(number::is_space).to_owned();
                }
            }
            items.push((child, mark));
        }
        if items.is_empty() {
            return Some(());
        }
        let indent = items.iter().map(|(_, mark)| width(mark)).max().unwrap_or(0);
        let breaks = if nested { 1 } else { 2 };
        self.open(breaks, 0, false);
        for (child, mark) in items {
            self.open(1, indent, false);
            self.walk(&[child], depth)?;
            let padding = " ".repeat((indent - width(&mark)) as usize);
            self.close(1, |text| {
                format!("{mark}{padding}{}", text.replace('\n', &format!("\n{}", " ".repeat(indent as usize))))
            });
        }
        // Trailing breaks of the last item do not extend past the list.
        let Some(list) = self.blocks.pop() else { return Some(()) };
        let leading = list.leading;
        let text = list.into_text();
        if !text.is_empty() {
            self.top().append(&text, leading, breaks);
        }
        Some(())
    }
}

/// List numbering, including what the original prints for indexes it was not designed for.
fn number(index: f64, numbering: &str) -> Option<String> {
    match numbering {
        "a" => Some(letters(index, b'a')),
        "A" => Some(letters(index, b'A')),
        "i" => roman(index).map(|text| text.to_lowercase()),
        "I" => roman(index),
        _ => Some(number::format(index)),
    }
}
fn letters(mut index: f64, first: u8) -> String {
    // `>> 0`: truncate, then wrap to a signed 32-bit integer.
    let to_int = |value: f64| if value.is_finite() { (value.trunc() % 4_294_967_296.0) as i64 as i32 } else { 0 };
    let mut digits = Vec::new();
    loop {
        index -= 1.0;
        digits.push(index % 26.0);
        index = f64::from(to_int(index / 26.0));
        if index <= 0.0 {
            break;
        }
    }
    let code = |digit: &f64| char::from_u32(to_int(f64::from(first) + digit) as u32).unwrap_or('\0');
    digits.iter().rev().map(code).collect()
}
fn roman(index: f64) -> Option<String> {
    const ONES: [&str; 4] = ["I", "X", "C", "M"];
    const FIVES: [&str; 3] = ["V", "L", "D"];
    let text = number::format(index);
    let mut output = Vec::new();
    for (place, digit) in text.chars().rev().enumerate() {
        let (one, five) = (ONES.get(place), FIVES.get(place).copied().unwrap_or("undefined"));
        let digit = digit.to_digit(10);
        output.push(match digit {
            Some(digit) if digit % 5 < 4 => {
                format!("{}{}", if digit < 5 { "" } else { five }, one?.repeat(digit as usize % 5))
            }
            _ => {
                let next = if digit == Some(4) { FIVES.get(place) } else { ONES.get(place + 1) };
                match (one, next) {
                    (None, None) => "NaN".to_owned(),
                    (one, next) => format!("{}{}", one.unwrap_or(&"undefined"), next.unwrap_or(&"undefined")),
                }
            }
        });
    }
    output.reverse();
    Some(output.concat())
}
