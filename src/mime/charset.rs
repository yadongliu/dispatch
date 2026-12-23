//! Character sets as libmime resolves them for headers. Unknown names read as UTF-8, never as an error.
//! `charsets.txt` holds its aliases and the single byte tables of iconv-lite (MIT).

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};
use std::collections::HashMap;
use std::sync::LazyLock;

struct Data {
    aliases: HashMap<&'static str, &'static str>,
    tables: HashMap<&'static str, &'static str>,
}
static DATA: LazyLock<Data> = LazyLock::new(|| {
    let mut data = Data { aliases: HashMap::new(), tables: HashMap::new() };
    for line in include_str!("charsets.txt").lines() {
        let mut fields = line.split('\t');
        let (kind, names, value) =
            (fields.next(), fields.next().unwrap_or_default(), fields.next().unwrap_or_default());
        if kind == Some("alias") {
            data.aliases.insert(names, value);
        } else {
            data.tables.extend(names.split(' ').map(|name| (name, value)));
        }
    }
    data
});

/// Common misspellings, such as `win1257` and `latin-1`, become the name they stand for.
pub fn normalize(charset: &str) -> String {
    let name = charset.to_lowercase();
    let name = match name.trim_matches(crate::js::number::is_space) {
        "" if charset.is_empty() => "utf-8",
        name => name,
    };
    if let Some(found) = DATA.aliases.get(name) {
        return (*found).to_owned();
    }
    let mut name = name.to_owned();
    // Each rule drops a prefix, and one separator, in front of a number.
    let numbered = |name: &str, prefixes: &[&str], replacement: &str| {
        prefixes.iter().find_map(|prefix| {
            let rest = name.strip_prefix(prefix)?;
            let rest = rest.strip_prefix(['-', '_']).unwrap_or(rest);
            rest.starts_with(|c: char| c.is_ascii_digit()).then(|| format!("{replacement}{rest}"))
        })
    };
    if let Some(utf) = numbered(&name, &["utf"], "utf-") {
        name = utf;
    }
    for prefix in ["us-ascii", "us_ascii", "usascii"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            name = format!("windows-1252{rest}");
            break;
        }
    }
    if let Some(windows) = numbered(&name, &["windows", "win"], "windows-") {
        name = windows;
    }
    if let Some(iso) = numbered(&name, &["latin", "iso-8859", "iso_8859", "iso8859", ""], "iso-8859-") {
        name = iso;
    }
    if let Some(iso) = numbered(&name, &["l"], "iso-8859-") {
        name = iso;
    }
    DATA.aliases.get(name.as_str()).map_or_else(|| name.to_uppercase(), |found| (*found).to_owned())
}

pub fn decode(bytes: &[u8], charset: &str) -> String {
    let name = normalize(charset);
    if matches!(name.to_ascii_lowercase().as_str(), "us-ascii" | "ascii" | "utf-8" | "7bit") {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let lower = name.to_lowercase();
    let year = lower.len().checked_sub(5).filter(|at| {
        lower.is_char_boundary(*at)
            && lower[*at..].starts_with(':')
            && lower[*at + 1..].bytes().all(|byte| byte.is_ascii_digit())
    });
    let key: String = lower[..year.unwrap_or(lower.len())].chars().filter(char::is_ascii_alphanumeric).collect();
    if let Some(table) = DATA.tables.get(key.as_str()) {
        let table: Vec<char> = table
            .split(' ')
            .map(|code| u32::from_str_radix(code, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}'))
            .collect();
        return bytes
            .iter()
            .map(|&byte| if byte < 128 { char::from(byte) } else { table[usize::from(byte) - 128] })
            .collect();
    }
    let encoding = match key.as_str() {
        "binary" => return bytes.iter().map(|&byte| char::from(byte)).collect(),
        "utf16" => return utf16(bytes),
        "utf16le" | "ucs2" => UTF_16LE,
        "utf16be" => UTF_16BE,
        // Names that iconv-lite accepts and the web platform does not.
        "932" | "cp932" | "windows932" => encoding_rs::SHIFT_JIS,
        "936" | "cp936" | "windows936" | "ms936" | "euccn" | "gb231280" | "gb23121980" => encoding_rs::GBK,
        "949" | "cp949" | "ms949" => encoding_rs::EUC_KR,
        "950" | "cp950" | "windows950" | "ms950" => encoding_rs::BIG5,
        "eucjp" => encoding_rs::EUC_JP,
        // UTF-7 can carry markup past a filter, and base64 and hex are not character sets: those
        // read as UTF-8 too, because the web platform does not know the names.
        _ if lower.starts_with("jis") || lower.starts_with("iso-2022-jp") || lower.starts_with("iso2022") => {
            encoding_rs::ISO_2022_JP
        }
        _ => match Encoding::for_label(lower.as_bytes()).or_else(|| Encoding::for_label(key.as_bytes())) {
            Some(encoding) if encoding != encoding_rs::REPLACEMENT => encoding,
            _ => return String::from_utf8_lossy(bytes).into_owned(),
        },
    };
    encoding.decode_with_bom_removal(bytes).0.into_owned()
}

/// Without a byte order mark, the order that yields more ASCII text.
fn utf16(bytes: &[u8]) -> String {
    let encoding = match bytes {
        [0xff, 0xfe, ..] => UTF_16LE,
        [0xfe, 0xff, ..] => UTF_16BE,
        _ => {
            let ascii = |high: usize| {
                bytes.as_chunks::<2>().0.iter().take(100).filter(|pair| pair[high] == 0 && pair[1 - high] != 0).count()
            };
            if ascii(0) > ascii(1) {
                UTF_16BE
            } else {
                UTF_16LE
            }
        }
    };
    encoding.decode_with_bom_removal(bytes).0.into_owned()
}

/// Whether a name found where it is not expected can really be a character set.
pub fn is_known(name: &str) -> bool {
    let key: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
    DATA.aliases.contains_key(name)
        || DATA.tables.contains_key(key.as_str())
        || Encoding::for_label(name.as_bytes()).is_some()
}
