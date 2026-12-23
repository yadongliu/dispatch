//! Mailbox names. IMAP sends anything beyond printable ASCII in a modified UTF-7.

use base64::engine::{general_purpose::NO_PAD, DecodePaddingMode, GeneralPurpose};
use base64::{alphabet::IMAP_MUTF7, Engine};

const DECODER: GeneralPurpose = GeneralPurpose::new(
    &IMAP_MUTF7,
    NO_PAD.with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
);

pub fn encode(path: &str) -> String {
    let mut output = String::with_capacity(path.len());
    let mut rest = path;
    let direct = |c: char| matches!(c, ' '..='~');
    while let Some(first) = rest.chars().next() {
        if direct(first) {
            output.push(first);
            if first == '&' {
                output.push('-');
            }
            rest = &rest[1..];
            continue;
        }
        let end = rest.find(direct).unwrap_or(rest.len());
        let bytes: Vec<u8> = rest[..end].encode_utf16().flat_map(u16::to_be_bytes).collect();
        output.push('&');
        output.push_str(&DECODER.encode(bytes));
        output.push('-');
        rest = &rest[end..];
    }
    output
}

/// Accepts what servers send, including names whose encoding is not closed.
pub fn decode(path: &str) -> String {
    let mut output = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find('&') {
        output.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '+' || c == ',')).unwrap_or(rest.len());
        let (text, after) = rest.split_at(end);
        if text.is_empty() && after.starts_with('-') {
            output.push('&');
        } else {
            // One character left over holds no whole byte.
            let whole = if text.len() % 4 == 1 { &text[..text.len() - 1] } else { text };
            let bytes = DECODER.decode(whole).unwrap_or_default();
            let units: Vec<u16> =
                bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect();
            output.push_str(&String::from_utf16_lossy(&units));
        }
        rest = after.strip_prefix('-').unwrap_or(after);
    }
    output + rest
}

/// The inbox is the one name that ignores case.
pub fn normalize(path: String) -> String {
    if path.eq_ignore_ascii_case("INBOX") {
        "INBOX".into()
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_survive_the_round_trip() {
        for (name, wire) in [
            ("Projects/日本語", "Projects/&ZeVnLIqe-"),
            ("R&D", "R&-D"),
            ("Entwürfe 😀", "Entw&APw-rfe &2D3eAA-"),
            ("plain", "plain"),
        ] {
            assert_eq!(encode(name), wire);
            assert_eq!(decode(wire), name);
        }
        assert_eq!(decode("&ZeVnLIqe"), "日本語");
        assert_eq!(normalize("inbox".into()), "INBOX");
    }
}
