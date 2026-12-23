//! Character references, resolved with the trie from the `entities` npm package (BSD-2-Clause,
//! © Felix Böhm) so that unterminated and ambiguous references read the same as in the
//! original implementation. `entities.b64` is that trie as little-endian 16-bit words.

use base64::Engine;
use std::sync::OnceLock;

const VALUE_LENGTH: u16 = 0xc000;
const FLAG: u16 = 0x2000;
const BRANCH_LENGTH: u16 = 0x1f80;
const JUMP_TABLE: u16 = 0x7f;

fn tree() -> &'static [u16] {
    static TREE: OnceLock<Vec<u16>> = OnceLock::new();
    TREE.get_or_init(|| {
        let text: String = include_str!("entities.b64").split_whitespace().collect();
        let bytes = base64::engine::general_purpose::STANDARD.decode(text).expect("the embedded table is valid");
        bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect()
    })
}

/// A decoded reference and the length of its source, `&` included.
pub struct Entity {
    pub text: String,
    pub length: usize,
}

/// Reads the reference whose `&` is at `start`. `None` leaves the ampersand as text.
pub fn decode(input: &[u8], start: usize, attribute: bool) -> Option<Entity> {
    if input.get(start + 1) == Some(&b'#') {
        numeric(input, start)
    } else {
        named(input, start, attribute)
    }
}

fn numeric(input: &[u8], start: usize) -> Option<Entity> {
    let hex = matches!(input.get(start + 2), Some(b'x' | b'X'));
    let digits = start + if hex { 3 } else { 2 };
    let radix = if hex { 16 } else { 10 };
    let mut index = digits;
    let mut value: u32 = 0;
    while let Some(digit) = input.get(index).and_then(|byte| char::from(*byte).to_digit(radix)) {
        value = value.saturating_mul(radix).saturating_add(digit);
        index += 1;
    }
    if index == digits {
        return None;
    }
    if input.get(index) == Some(&b';') {
        index += 1;
    }
    Some(Entity { text: replacement(value).to_string(), length: index - start })
}

/// Windows-1252 readings of the C1 controls, and U+FFFD for anything that is not a character.
fn replacement(value: u32) -> char {
    const C1: [u32; 32] = [
        8364, 0, 8218, 402, 8222, 8230, 8224, 8225, 710, 8240, 352, 8249, 338, 0, 381, 0, 0, 8216, 8217, 8220, 8221,
        8226, 8211, 8212, 732, 8482, 353, 8250, 339, 0, 382, 376,
    ];
    let mapped = match value {
        0 => 0xfffd,
        128..=159 if C1[value as usize - 128] != 0 => C1[value as usize - 128],
        other => other,
    };
    char::from_u32(mapped).unwrap_or('\u{fffd}')
}

fn value_length(node: u16) -> usize {
    usize::from((node & VALUE_LENGTH) >> 14)
}

fn value(node: usize) -> String {
    let tree = tree();
    let units = match value_length(tree[node]) {
        1 => vec![tree[node] & !(VALUE_LENGTH | FLAG)],
        2 => vec![tree[node + 1]],
        _ => vec![tree[node + 1], tree[node + 2]],
    };
    String::from_utf16_lossy(&units)
}

fn named(input: &[u8], start: usize, attribute: bool) -> Option<Entity> {
    let tree = tree();
    let mut offset = start + 1;
    let mut node = 0;
    // The longest reference so far that may omit its semicolon, and where it ended.
    let mut legacy: Option<(usize, usize)> = None;
    let unterminated =
        |legacy: Option<(usize, usize)>| legacy.map(|(node, end)| Entity { text: value(node), length: end - start });
    while offset < input.len() {
        // A run of characters with a single continuation is stored packed.
        if value_length(tree[node]) == 0 && tree[node] & FLAG != 0 {
            let length = usize::from((tree[node] & BRANCH_LENGTH) >> 7);
            for position in 0..length {
                let expected = if position == 0 {
                    tree[node] & JUMP_TABLE
                } else {
                    let packed = tree[node + 1 + ((position - 1) >> 1)];
                    if (position - 1) % 2 == 0 {
                        packed & 0xff
                    } else {
                        packed >> 8
                    }
                };
                match input.get(offset) {
                    // Input ended inside the run: only text accepts the shorter reference.
                    None => return if attribute { None } else { unterminated(legacy) },
                    Some(byte) if u16::from(*byte) == expected => offset += 1,
                    Some(_) => return unterminated(legacy),
                }
            }
            node += 1 + (length >> 1);
        }
        let Some(&byte) = input.get(offset) else { break };
        let length = value_length(tree[node]);
        if byte == b';' && length != 0 && tree[node] & FLAG != 0 {
            return Some(Entity { text: value(node), length: offset + 1 - start });
        }
        let Some(next) = branch(tree[node], node + length.max(1), byte) else {
            if attribute && (length == 0 || byte == b'=' || byte.is_ascii_alphanumeric()) {
                return None;
            }
            return unterminated(legacy);
        };
        node = next;
        if value_length(tree[node]) != 0 {
            if byte == b';' {
                return Some(Entity { text: value(node), length: offset + 1 - start });
            }
            if tree[node] & FLAG == 0 {
                legacy = Some((node, offset + 1));
            }
        }
        offset += 1;
    }
    match legacy {
        Some((found, _)) if attribute && found != node => None,
        _ => unterminated(legacy),
    }
}

fn branch(current: u16, first: usize, byte: u8) -> Option<usize> {
    let tree = tree();
    let count = usize::from((current & BRANCH_LENGTH) >> 7);
    let jump = usize::from(current & JUMP_TABLE);
    let byte = usize::from(byte);
    if count == 0 {
        return (jump != 0 && byte == jump).then_some(first);
    }
    if jump != 0 {
        let slot = byte.checked_sub(jump).filter(|slot| *slot < count)?;
        return usize::from(tree[first + slot]).checked_sub(1);
    }
    // Keys are packed two to a word, followed by one target for each key.
    let key = |index: usize| usize::from((tree[first + (index >> 1)] >> ((index & 1) * 8)) & 0xff);
    let found = (0..count).find(|index| key(*index) == byte)?;
    Some(usize::from(tree[first + count.div_ceil(2) + found]))
}
