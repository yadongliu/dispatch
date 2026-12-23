//! A forgiving HTML parser that builds the same tree as htmlparser2 10 in HTML mode. Nodes live
//! in one vector, so hostile nesting cannot exhaust the stack when the tree is dropped.

use super::entities;
use std::collections::HashMap;

pub const ROOT: usize = 0;

pub enum Kind {
    Text(String),
    Tag,
    /// Script, style, comment or declaration: never rendered.
    Hidden,
}

pub struct Node {
    pub kind: Kind,
    pub name: String,
    pub attributes: HashMap<String, String>,
    pub parent: usize,
    pub children: Vec<usize>,
}

pub fn parse(html: &str) -> Vec<Node> {
    let mut tokenizer = Tokenizer {
        text: html,
        input: html.as_bytes(),
        state: State::Text,
        start: 0,
        index: 0,
        special: None,
        matched: 0,
        tree: Tree::new(),
    };
    tokenizer.run();
    tokenizer.tree.nodes
}

fn implied_end(opening: &str) -> &'static [&'static str] {
    const FORM: &[&str] = &["input", "option", "optgroup", "select", "button", "datalist", "textarea"];
    match opening {
        "tr" => &["tr", "th", "td"],
        "th" => &["th"],
        "td" => &["thead", "th", "td"],
        "body" => &["head", "link", "script"],
        "li" => &["li"],
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "address" | "article" | "aside" | "blockquote" | "details"
        | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer" | "form" | "header" | "hr" | "main"
        | "nav" | "ol" | "pre" | "section" | "table" | "ul" => &["p"],
        "select" | "input" | "output" | "button" | "datalist" | "textarea" => FORM,
        "option" => &["option"],
        "optgroup" => &["optgroup", "option"],
        "dd" | "dt" => &["dd", "dt"],
        "rt" | "rp" => &["rt", "rp"],
        "tbody" | "tfoot" => &["thead", "tbody"],
        _ => &[],
    }
}

fn is_void(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "basefont"
            | "br"
            | "col"
            | "command"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "isindex"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}
fn is_foreign(name: &str) -> bool {
    matches!(name, "math" | "svg")
}
fn is_integration(name: &str) -> bool {
    matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml" | "foreignobject" | "desc" | "title")
}

/// Turns tokens into nodes: implied end tags, void elements, foreign content.
struct Tree {
    nodes: Vec<Node>,
    open_nodes: Vec<usize>,
    last_text: Option<usize>,
    open_names: Vec<String>,
    foreign: Vec<bool>,
    tag: String,
    attributes: Option<HashMap<String, String>>,
    attribute: String,
    value: String,
}

impl Tree {
    fn new() -> Self {
        let root = Node {
            kind: Kind::Hidden,
            name: String::new(),
            attributes: HashMap::new(),
            parent: ROOT,
            children: Vec::new(),
        };
        Tree {
            nodes: vec![root],
            open_nodes: vec![ROOT],
            last_text: None,
            open_names: Vec::new(),
            foreign: vec![false],
            tag: String::new(),
            attributes: None,
            attribute: String::new(),
            value: String::new(),
        }
    }
    fn add(&mut self, kind: Kind, name: String, attributes: HashMap<String, String>) -> usize {
        let parent = self.open_nodes.last().copied().unwrap_or(ROOT);
        let id = self.nodes.len();
        self.nodes.push(Node { kind, name, attributes, parent, children: Vec::new() });
        self.nodes[parent].children.push(id);
        self.last_text = None;
        id
    }
    fn text(&mut self, data: &str) {
        if let Some(Kind::Text(text)) = self.last_text.map(|id| &mut self.nodes[id].kind) {
            text.push_str(data);
            return;
        }
        let id = self.add(Kind::Text(data.to_owned()), String::new(), HashMap::new());
        self.last_text = Some(id);
    }
    fn hidden(&mut self) {
        self.add(Kind::Hidden, String::new(), HashMap::new());
    }
    fn open(&mut self, name: String, attributes: HashMap<String, String>) {
        let kind = if matches!(name.as_str(), "script" | "style") { Kind::Hidden } else { Kind::Tag };
        let id = self.add(kind, name, attributes);
        self.open_nodes.push(id);
    }
    fn close(&mut self) {
        self.last_text = None;
        if self.open_nodes.len() > 1 {
            self.open_nodes.pop();
        }
    }
    fn begin_tag(&mut self, name: String) {
        let ends = implied_end(&name);
        while self.open_names.last().is_some_and(|open| ends.contains(&open.as_str())) {
            self.open_names.pop();
            self.close();
        }
        if !is_void(&name) {
            self.open_names.push(name.clone());
            if is_foreign(&name) {
                self.foreign.push(true);
            } else if is_integration(&name) {
                self.foreign.push(false);
            }
        }
        self.tag = name;
        self.attributes = Some(HashMap::new());
    }
    fn finish_tag(&mut self) {
        let name = std::mem::take(&mut self.tag);
        let void = is_void(&name);
        if let Some(attributes) = self.attributes.take() {
            self.open(name, attributes);
        }
        if void {
            self.close();
        }
    }
    fn finish_empty_tag(&mut self) {
        let name = self.tag.clone();
        self.finish_tag();
        if self.open_names.last() == Some(&name) {
            self.open_names.pop();
            self.close();
        }
    }
    fn self_closing(&mut self) {
        if self.foreign.last() == Some(&true) {
            self.finish_empty_tag();
        } else {
            self.finish_tag();
        }
    }
    fn end_tag(&mut self, name: String) {
        if is_foreign(&name) || is_integration(&name) {
            self.foreign.pop();
        }
        if is_void(&name) {
            if name == "br" {
                self.open(name, HashMap::new());
                self.close();
            }
        } else if let Some(position) = self.open_names.iter().rposition(|open| *open == name) {
            for _ in position..self.open_names.len() {
                self.close();
            }
            self.open_names.truncate(position);
        } else if name == "p" {
            self.begin_tag(name);
            self.finish_empty_tag();
        }
    }
    fn finish_attribute(&mut self) {
        let value = std::mem::take(&mut self.value);
        if let Some(attributes) = &mut self.attributes {
            attributes.entry(self.attribute.clone()).or_insert(value);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Text,
    BeforeTagName,
    TagName,
    SelfClosingTag,
    BeforeClosingTagName,
    ClosingTagName,
    AfterClosingTagName,
    BeforeAttributeName,
    AttributeName,
    AfterAttributeName,
    BeforeAttributeValue,
    QuotedValue(u8),
    UnquotedValue,
    BeforeDeclaration,
    Declaration,
    Instruction,
    BeforeComment,
    CdataStart,
    SpecialComment,
    /// Runs to this terminator.
    CommentLike(&'static [u8]),
    BeforeSpecialS,
    BeforeSpecialT,
    SpecialStart,
    SpecialTag,
}

/// The original marks "no section" with -1, which later slices from the end of the input.
const NO_SECTION: usize = usize::MAX;
const TITLE: &[u8] = b"</title";

struct Tokenizer<'a> {
    text: &'a str,
    input: &'a [u8],
    state: State,
    start: usize,
    index: usize,
    /// Closing sequence of the raw text element being read.
    special: Option<&'static [u8]>,
    matched: usize,
    tree: Tree,
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\t' | 0x0c | b'\r')
}
fn ends_tag_section(byte: u8) -> bool {
    byte == b'/' || byte == b'>' || is_space(byte)
}

impl Tokenizer<'_> {
    fn run(&mut self) {
        while self.index < self.input.len() {
            self.step(self.input[self.index]);
            self.index += 1;
        }
        self.finish();
    }
    fn slice(&self) -> &str {
        &self.text[self.start..self.index]
    }
    fn emit_text(&mut self) {
        if self.start < self.index {
            self.tree.text(&self.text[self.start..self.index]);
        }
    }
    fn restart(&mut self, state: State) {
        self.state = state;
        self.start = self.index + 1;
    }
    /// Moves to the next such byte, or to the last byte of the input.
    fn skip_to(&mut self, byte: u8) -> bool {
        let from = (self.index + 1).min(self.input.len());
        match self.input[from..].iter().position(|other| *other == byte) {
            Some(distance) => {
                self.index = from + distance;
                true
            }
            None => {
                self.index = self.input.len() - 1;
                false
            }
        }
    }
    /// True when a reference was consumed; the index is then on its last byte.
    fn entity(&mut self, attribute: bool) {
        let Some(entity) = entities::decode(self.input, self.index, attribute) else { return };
        if attribute {
            self.tree.value.push_str(&self.text[self.start..self.index]);
            self.tree.value.push_str(&entity.text);
        } else {
            self.emit_text();
            self.tree.text(&entity.text);
        }
        self.start = self.index + entity.length;
        self.index = self.start - 1;
    }
    fn step(&mut self, c: u8) {
        match self.state {
            State::Text => match c {
                b'<' => {
                    self.emit_text();
                    self.state = State::BeforeTagName;
                    self.start = self.index;
                }
                b'&' => self.entity(false),
                _ => {}
            },
            State::BeforeTagName => match c {
                b'!' => self.restart(State::BeforeDeclaration),
                b'?' => self.restart(State::Instruction),
                b'/' => self.state = State::BeforeClosingTagName,
                _ if c.is_ascii_alphabetic() => {
                    self.start = self.index;
                    self.state = match c | 0x20 {
                        b's' => State::BeforeSpecialS,
                        b't' | b'x' => State::BeforeSpecialT,
                        _ => State::TagName,
                    };
                }
                _ => {
                    self.state = State::Text;
                    self.step(c);
                }
            },
            State::BeforeSpecialS => self.special_start(
                c,
                match c | 0x20 {
                    b'c' => Some(b"</script"),
                    b't' => Some(b"</style"),
                    _ => None,
                },
            ),
            State::BeforeSpecialT => self.special_start(
                c,
                match c | 0x20 {
                    b'i' => Some(TITLE),
                    b'e' => Some(b"</textarea"),
                    b'm' => Some(b"</xmp"),
                    _ => None,
                },
            ),
            State::SpecialStart => {
                let sequence = self.special.unwrap_or_default();
                let complete = self.matched == sequence.len();
                let matches = if complete { ends_tag_section(c) } else { c | 0x20 == sequence[self.matched] };
                if matches && !complete {
                    self.matched += 1;
                    return;
                }
                if !matches {
                    self.special = None;
                }
                self.matched = 0;
                self.state = State::TagName;
                self.step(c);
            }
            State::TagName => {
                if ends_tag_section(c) {
                    let name = self.slice().to_lowercase();
                    self.tree.begin_tag(name);
                    self.start = NO_SECTION;
                    self.state = State::BeforeAttributeName;
                    self.step(c);
                }
            }
            State::BeforeClosingTagName => {
                if c == b'>' {
                    self.state = State::Text;
                } else if !is_space(c) {
                    self.state = if c.is_ascii_alphabetic() { State::ClosingTagName } else { State::SpecialComment };
                    self.start = self.index;
                }
            }
            State::ClosingTagName => {
                if c == b'>' || is_space(c) {
                    let name = self.slice().to_lowercase();
                    self.tree.end_tag(name);
                    self.start = NO_SECTION;
                    self.state = State::AfterClosingTagName;
                    self.step(c);
                }
            }
            State::AfterClosingTagName => {
                if c == b'>' || self.skip_to(b'>') {
                    self.restart(State::Text);
                }
            }
            State::BeforeAttributeName => match c {
                b'>' => {
                    self.tree.finish_tag();
                    self.matched = 0;
                    self.restart(if self.special.is_some() { State::SpecialTag } else { State::Text });
                }
                b'/' => self.state = State::SelfClosingTag,
                _ if is_space(c) => {}
                _ => {
                    self.state = State::AttributeName;
                    self.start = self.index;
                }
            },
            State::SelfClosingTag => {
                if c == b'>' {
                    self.tree.self_closing();
                    self.special = None;
                    self.restart(State::Text);
                } else if !is_space(c) {
                    self.state = State::BeforeAttributeName;
                    self.step(c);
                }
            }
            State::AttributeName => {
                if c == b'=' || ends_tag_section(c) {
                    self.tree.attribute = self.slice().to_lowercase();
                    self.start = self.index;
                    self.state = State::AfterAttributeName;
                    self.step(c);
                }
            }
            State::AfterAttributeName => {
                if c == b'=' {
                    self.state = State::BeforeAttributeValue;
                } else if c == b'/' || c == b'>' {
                    self.tree.finish_attribute();
                    self.start = NO_SECTION;
                    self.state = State::BeforeAttributeName;
                    self.step(c);
                } else if !is_space(c) {
                    self.tree.finish_attribute();
                    self.state = State::AttributeName;
                    self.start = self.index;
                }
            }
            State::BeforeAttributeValue => {
                if c == b'"' || c == b'\'' {
                    self.restart(State::QuotedValue(c));
                } else if !is_space(c) {
                    self.start = self.index;
                    self.state = State::UnquotedValue;
                    self.step(c);
                }
            }
            State::QuotedValue(quote) => {
                if c == quote {
                    self.end_value();
                } else if c == b'&' {
                    self.entity(true);
                }
            }
            State::UnquotedValue => {
                if is_space(c) || c == b'>' {
                    self.end_value();
                    self.step(c);
                } else if c == b'&' {
                    self.entity(true);
                }
            }
            State::BeforeDeclaration => {
                self.matched = 0;
                self.state = match c {
                    b'[' => State::CdataStart,
                    b'-' => State::BeforeComment,
                    _ => State::Declaration,
                };
            }
            State::CdataStart => {
                const CDATA: &[u8] = b"CDATA[";
                if c != CDATA[self.matched] {
                    self.matched = 0;
                    self.state = State::Declaration;
                    self.step(c);
                } else {
                    self.matched += 1;
                    if self.matched == CDATA.len() {
                        self.matched = 0;
                        self.restart(State::CommentLike(b"]]>"));
                    }
                }
            }
            State::Declaration | State::Instruction | State::SpecialComment => {
                if c == b'>' || self.skip_to(b'>') {
                    self.tree.hidden();
                    self.restart(State::Text);
                }
            }
            State::BeforeComment => {
                if c == b'-' {
                    // `<!-->` is a complete comment.
                    self.matched = 2;
                    self.restart(State::CommentLike(b"-->"));
                } else {
                    self.state = State::Declaration;
                }
            }
            State::CommentLike(end) => {
                if c == end[self.matched] {
                    self.matched += 1;
                    if self.matched == end.len() {
                        self.tree.hidden();
                        self.matched = 0;
                        self.restart(State::Text);
                    }
                } else if self.matched == 0 {
                    if self.skip_to(end[0]) {
                        self.matched = 1;
                    }
                } else if c != end[self.matched - 1] {
                    self.matched = 0;
                }
            }
            State::SpecialTag => self.special_text(c),
        }
    }
    fn special_start(&mut self, c: u8, sequence: Option<&'static [u8]>) {
        if sequence.is_some() {
            self.special = sequence;
            self.matched = 4;
            self.state = State::SpecialStart;
        } else {
            self.state = State::TagName;
            self.step(c);
        }
    }
    fn special_text(&mut self, c: u8) {
        let sequence = self.special.unwrap_or_default();
        if self.matched == sequence.len() {
            if c == b'>' || is_space(c) {
                let end = self.index - sequence.len();
                if self.start < end {
                    self.tree.text(&self.text[self.start..end]);
                }
                self.special = None;
                self.start = end + 2;
                self.state = State::ClosingTagName;
                self.step(c);
                return;
            }
            self.matched = 0;
        }
        if c | 0x20 == sequence[self.matched] {
            self.matched += 1;
        } else if self.matched == 0 {
            if sequence == TITLE {
                if c == b'&' {
                    self.entity(false);
                }
            } else if self.skip_to(b'<') {
                self.matched = 1;
            }
        } else {
            self.matched = usize::from(c == b'<');
        }
    }
    fn end_value(&mut self) {
        self.tree.value.push_str(&self.text[self.start..self.index]);
        self.start = NO_SECTION;
        self.tree.finish_attribute();
        self.state = State::BeforeAttributeName;
    }
    fn finish(&mut self) {
        match self.state {
            State::CommentLike(_) => {
                if self.start < self.index {
                    self.tree.hidden();
                }
            }
            State::TagName
            | State::BeforeAttributeName
            | State::BeforeAttributeValue
            | State::AfterAttributeName
            | State::AttributeName
            | State::QuotedValue(_)
            | State::UnquotedValue
            | State::ClosingTagName => {}
            _ if self.start == NO_SECTION => {
                // Only the last character of an unfinished tag is kept, as in the original.
                let last =
                    self.text.chars().next_back().map(|last| if last.len_utf16() == 1 { last } else { '\u{fffd}' });
                self.tree.text(&last.map(String::from).unwrap_or_default());
            }
            _ => self.emit_text(),
        }
    }
}
