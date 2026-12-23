//! JavaScript's conversions between strings and numbers, where source data depends on them.

/// White space and line terminators as `\s` and `trim()` define them.
pub fn is_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// `Number(text)`.
pub fn parse(text: &str) -> f64 {
    let text = text.trim_matches(is_space);
    let radix = |digits: &str, radix: u32| {
        if digits.is_empty() {
            return f64::NAN;
        }
        digits
            .chars()
            .try_fold(0.0, |total, c| Some(total * f64::from(radix) + f64::from(c.to_digit(radix)?)))
            .unwrap_or(f64::NAN)
    };
    match text.get(..2) {
        Some("0x" | "0X") => return radix(&text[2..], 16),
        Some("0o" | "0O") => return radix(&text[2..], 8),
        Some("0b" | "0B") => return radix(&text[2..], 2),
        _ => {}
    }
    match text {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        // Rust also accepts words such as "inf" and "nan".
        _ if text.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) => text.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// `String(value)`.
pub fn format(value: f64) -> String {
    let size = value.abs();
    if value.is_nan() {
        "NaN".to_owned()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
    } else if size == 0.0 {
        "0".to_owned()
    } else if (1e-6..1e21).contains(&size) {
        value.to_string()
    } else {
        let text = format!("{value:e}");
        if text.contains("e-") {
            text
        } else {
            text.replace('e', "e+")
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_convert_as_in_javascript() {
        for (text, expected) in [
            ("", "0"),
            (" 5 ", "5"),
            ("0x1F", "31"),
            ("-3", "-3"),
            ("1.50", "1.5"),
            ("1e21", "1e+21"),
            ("inf", "NaN"),
            ("3a", "NaN"),
            ("-Infinity", "-Infinity"),
            ("1e-7", "1e-7"),
            (".5", "0.5"),
            ("0x", "NaN"),
            ("-0", "0"),
        ] {
            assert_eq!(super::format(super::parse(text)), expected, "{text:?}");
        }
    }
}
