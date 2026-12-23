//! HTML to plain text, matching html-to-text 10 with the settings mailparser uses: lines wrap at
//! 80 columns, links and images print their targets, and tables read as inline text.

mod dom;
mod entities;
mod render;

use std::collections::HashMap;

/// Deepest nesting converted; markup beyond it yields no text.
const MAX_DEPTH: usize = 1000;
/// The renderer recurses once or twice per level, so it gets its own generous stack.
const STACK_BYTES: usize = 64 << 20;

/// Converts bounded HTML on its own thread. `None` when there is nothing to convert.
/// Dropping the future abandons the result; the input bound keeps the thread short-lived.
pub async fn to_text(html: String, max_length: usize) -> Option<String> {
    let html = html.replace("\r\n", "\n");
    if html.is_empty() {
        return None;
    }
    if html.encode_utf16().count() > max_length || exceeds_depth(&html) {
        return Some(String::new());
    }
    let (done, result) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let _ = done.send(render::render(&dom::parse(&html), MAX_DEPTH));
        })
        .ok()?;
    // Markup the renderer cannot format gives empty text, like markup that is too deep.
    Some(result.await.ok().flatten().unwrap_or_default())
}

/// One linear pass over the tags, ahead of building any tree.
fn exceeds_depth(html: &str) -> bool {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
    ];
    const IMPLIED_END: &[&str] =
        &["p", "li", "dt", "dd", "option", "optgroup", "tr", "td", "th", "thead", "tbody", "tfoot", "rt", "rp"];
    let bytes = html.as_bytes();
    let find = |from: usize, text: &str| html.get(from..).and_then(|rest| rest.find(text)).map(|at| from + at);
    let mut stack: Vec<String> = Vec::new();
    let mut open: HashMap<String, usize> = HashMap::new();
    let mut next = find(0, "<");
    while let Some(tag) = next {
        let mut position = tag + 1;
        if html[position..].starts_with("!--") {
            next = find(position + 3, "-->").and_then(|end| find(end + 3, "<"));
            continue;
        }
        let closing = bytes.get(position) == Some(&b'/');
        position += usize::from(closing);
        let length =
            bytes[position..].iter().take_while(|byte| byte.is_ascii_alphanumeric() || b"-:_".contains(byte)).count();
        if length == 0 {
            next = find(position, "<");
            continue;
        }
        let name = html[position..position + length].to_lowercase();
        let Some(end) = find(position + length, ">") else { return false };
        next = find(end + 1, "<");
        if VOID.contains(&name.as_str()) || IMPLIED_END.contains(&name.as_str()) {
            continue;
        }
        if !closing {
            *open.entry(name.clone()).or_default() += 1;
            stack.push(name);
            if stack.len() > MAX_DEPTH {
                return true;
            }
        } else if open.get(&name).is_some_and(|count| *count > 0) {
            while let Some(popped) = stack.pop() {
                if let Some(count) = open.get_mut(&popped) {
                    *count -= 1;
                }
                if popped == name {
                    break;
                }
            }
        }
    }
    false
}
