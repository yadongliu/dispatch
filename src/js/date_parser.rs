//! `Date.parse`, including the lenient reading of older formats in V8. Message and server dates
//! come in many forms, and callers compare and page by the instants the Node version read.

use super::date::from_parts;
use super::number::is_space;

/// Milliseconds since the epoch, or `None` for "Invalid Date".
pub fn parse(text: &str) -> Option<i64> {
    // V8 takes a NUL for the end.
    let text: Vec<char> = text.chars().take_while(|c| *c != '\0').collect();
    let mut parser =
        Parser { scanner: Scanner::new(&text), day: Day::default(), time: Time::default(), zone: Zone::default() };
    parser.run()?;
    let (year, month, day) = parser.day.finish()?;
    let [hour, minute, second, milli] = parser.time.finish()?;
    let ms = from_parts(year, month, day, hour, minute, second, milli);
    let ms = match parser.zone.offset() {
        Some(seconds) => ms - seconds * 1000,
        None => local_to_utc(ms),
    };
    (ms.abs() <= 8_640_000_000_000_000).then_some(ms)
}

/// Reads wall clock time in the time zone of this computer.
fn local_to_utc(ms: i64) -> i64 {
    let offset_at = |ms: i64| {
        let seconds = ms.div_euclid(1000) as libc::time_t;
        // SAFETY: localtime_r only writes the structure it is given.
        unsafe {
            let mut fields: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&seconds, &mut fields).is_null() {
                0
            } else {
                fields.tm_gmtoff * 1000
            }
        }
    };
    // The offset in force just before the wall time decides hours that are skipped or repeated.
    let first = ms - offset_at(ms - 86_400_000);
    if offset_at(first) == ms - first {
        first
    } else {
        ms - offset_at(ms - offset_at(first)).min(offset_at(first))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Word {
    Month(i64),
    HalfDay(i64),
    Zone(i64),
    TimeSeparator,
    Unknown,
}
#[derive(Clone, Copy, PartialEq)]
enum Token {
    Number { value: i64, length: usize },
    Symbol(char),
    Word { word: Word, z: bool },
    Space,
    Other,
    End,
}
impl Token {
    fn fixed(self, digits: usize) -> Option<i64> {
        match self {
            Token::Number { value, length } if length == digits => Some(value),
            _ => None,
        }
    }
    fn is_number(self) -> bool {
        matches!(self, Token::Number { .. })
    }
    fn sign(self) -> Option<i64> {
        match self {
            Token::Symbol('+') => Some(1),
            Token::Symbol('-') => Some(-1),
            _ => None,
        }
    }
}

fn keyword(letters: &str, length: usize) -> Word {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    if let Some(month) = MONTHS.iter().position(|month| *month == letters) {
        return Word::Month(month as i64 + 1);
    }
    if length > 3 {
        return Word::Unknown;
    }
    match letters {
        "am" => Word::HalfDay(0),
        "pm" => Word::HalfDay(12),
        "ut" | "utc" | "z" | "gmt" => Word::Zone(0),
        "cdt" | "est" => Word::Zone(-5),
        "cst" | "mdt" => Word::Zone(-6),
        "edt" => Word::Zone(-4),
        "mst" | "pdt" => Word::Zone(-7),
        "pst" => Word::Zone(-8),
        "t" => Word::TimeSeparator,
        _ => Word::Unknown,
    }
}

struct Scanner<'a> {
    text: &'a [char],
    at: usize,
    next: Token,
}
impl<'a> Scanner<'a> {
    fn new(text: &'a [char]) -> Self {
        let mut scanner = Self { text, at: 0, next: Token::End };
        scanner.next = scanner.scan();
        scanner
    }
    fn take(&mut self) -> Token {
        let next = self.scan();
        std::mem::replace(&mut self.next, next)
    }
    fn skip(&mut self, symbol: char) -> bool {
        let found = self.next == Token::Symbol(symbol);
        if found {
            self.take();
        }
        found
    }
    fn skip_while(&mut self, test: impl Fn(char) -> bool) -> &'a [char] {
        let start = self.at;
        while self.text.get(self.at).is_some_and(|c| test(*c)) {
            self.at += 1;
        }
        &self.text[start..self.at]
    }
    fn scan(&mut self) -> Token {
        let Some(&c) = self.text.get(self.at) else { return Token::End };
        if c.is_ascii_digit() {
            let digits = self.skip_while(|c| c.is_ascii_digit());
            let significant = digits.iter().skip_while(|c| **c == '0').take(9);
            let value = significant.fold(0, |value, c| value * 10 + i64::from(*c as u32 - '0' as u32));
            return Token::Number { value, length: digits.len() };
        }
        if matches!(c, ':' | '-' | '+' | '.' | ')') {
            self.at += 1;
            return Token::Symbol(c);
        }
        if c >= 'A' && !is_space(c) {
            let letters = self.skip_while(|c| c >= 'A' && !is_space(c));
            let prefix: String = letters.iter().take(3).map(char::to_ascii_lowercase).collect();
            return Token::Word { word: keyword(&prefix, letters.len()), z: prefix == "z" && letters.len() == 1 };
        }
        if is_space(c) {
            self.at += 1;
            return Token::Space;
        }
        if c == '(' {
            self.skip_parentheses();
            return Token::Other;
        }
        self.at += 1;
        Token::Other
    }
    fn skip_parentheses(&mut self) {
        let mut depth = 0;
        while let Some(&c) = self.text.get(self.at) {
            depth += i32::from(c == '(') - i32::from(c == ')');
            self.at += 1;
            if depth <= 0 {
                break;
            }
        }
    }
}

fn is_day(value: i64) -> bool {
    (1..=31).contains(&value)
}
fn is_month(value: i64) -> bool {
    (1..=12).contains(&value)
}
/// Minutes and seconds.
fn is_sixtieth(value: i64) -> bool {
    (0..60).contains(&value)
}

#[derive(Default)]
struct Day {
    parts: Vec<i64>,
    month: Option<i64>,
    iso: bool,
}
impl Day {
    fn add(&mut self, value: i64) -> Option<()> {
        (self.parts.len() < 3).then(|| self.parts.push(value))
    }
    fn finish(mut self) -> Option<(i64, i64, i64)> {
        if self.parts.is_empty() {
            return None;
        }
        let given = self.parts.len();
        self.parts.resize(3, 1);
        let [a, b, c] = self.parts[..] else { return None };
        let (mut year, month, day) = match self.month {
            None if self.iso || (given == 3 && !is_day(a)) || !is_day(a) => (a, b, c),
            None => (c, a, b),
            Some(month) if !is_day(a) => (a, month, b),
            Some(month) => (b, month, a),
        };
        if !self.iso {
            year += match year {
                0..=49 => 2000,
                50..=99 => 1900,
                _ => 0,
            };
        }
        (is_month(month) && is_day(day)).then_some((year, month, day))
    }
}

#[derive(Default)]
struct Time {
    parts: Vec<i64>,
    half_day: Option<i64>,
}
impl Time {
    fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }
    fn expects(&self, value: i64) -> bool {
        match self.parts.len() {
            1 | 2 => is_sixtieth(value),
            3 => (0..1000).contains(&value),
            _ => false,
        }
    }
    fn add(&mut self, value: i64) -> Option<()> {
        (self.parts.len() < 4).then(|| self.parts.push(value))
    }
    fn add_final(&mut self, value: i64) {
        self.parts.push(value);
        self.parts.resize(4, 0);
    }
    fn finish(mut self) -> Option<[i64; 4]> {
        self.parts.resize(4, 0);
        let [mut hour, minute, second, milli] = self.parts[..] else { return None };
        if let Some(offset) = self.half_day {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        let ordinary =
            (0..24).contains(&hour) && is_sixtieth(minute) && is_sixtieth(second) && (0..1000).contains(&milli);
        // Midnight at the end of a day.
        let midnight = hour == 24 && minute <= 0 && second <= 0 && milli <= 0;
        (ordinary || midnight).then_some([hour, minute, second, milli])
    }
}

#[derive(Default)]
struct Zone {
    sign: Option<i64>,
    hour: Option<i64>,
    minute: Option<i64>,
}
impl Zone {
    fn set(&mut self, hours: i64) {
        *self = Zone { sign: Some(if hours < 0 { -1 } else { 1 }), hour: Some(hours.abs()), minute: Some(0) };
    }
    fn is_utc(&self) -> bool {
        self.hour == Some(0) && self.minute == Some(0)
    }
    fn expects(&self, value: i64) -> bool {
        self.hour.is_some() && self.minute.is_none() && is_sixtieth(value)
    }
    /// Seconds east of UTC. `None` means local time.
    fn offset(&self) -> Option<i64> {
        Some(self.sign? * (self.hour.unwrap_or(0) * 3600 + self.minute.unwrap_or(0) * 60))
    }
}

/// The digits after a decimal point, as thousandths.
fn milliseconds(token: Token) -> Option<i64> {
    let Token::Number { value, length } = token else { return None };
    Some(match length {
        1 => value * 100,
        2 => value * 10,
        3 => value,
        _ => value / 10_i64.pow(length.min(9) as u32 - 3),
    })
}

struct Parser<'a> {
    scanner: Scanner<'a>,
    day: Day,
    time: Time,
    zone: Zone,
}
impl Parser<'_> {
    fn run(&mut self) -> Option<()> {
        let mut token = self.iso()?;
        let mut number_seen = !self.day.parts.is_empty();
        while token != Token::End {
            match token {
                Token::Number { value, .. } => {
                    number_seen = true;
                    self.number(value)?;
                }
                Token::Word { word: Word::HalfDay(offset), .. } if !self.time.is_empty() => {
                    self.time.half_day = Some(offset)
                }
                Token::Word { word: Word::Month(month), .. } => {
                    self.day.month = Some(month);
                    self.scanner.skip('-');
                }
                Token::Word { word: Word::Zone(hours), .. } if number_seen => self.zone.set(hours),
                // Unknown words may come first, set apart from the first number.
                Token::Word { .. } => {
                    if number_seen || self.scanner.next.is_number() {
                        return None;
                    }
                }
                Token::Symbol('+' | '-') if self.zone.is_utc() || !self.time.is_empty() => {
                    self.zone.sign = token.sign();
                    self.offset()?;
                    number_seen = true;
                }
                Token::Symbol('+' | '-' | ')') if number_seen => return None,
                _ => {}
            }
            token = self.scanner.take();
        }
        Some(())
    }
    fn number(&mut self, value: i64) -> Option<()> {
        let scanner = &mut self.scanner;
        if scanner.skip(':') {
            if scanner.skip(':') {
                if !self.time.is_empty() {
                    return None;
                }
                self.time.add(value)?;
                self.time.add(0)?;
            } else {
                self.time.add(value)?;
                scanner.skip('.');
            }
        } else if scanner.next == Token::Symbol('.') && self.time.expects(value) {
            scanner.take();
            self.time.add(value)?;
            let fraction = milliseconds(scanner.take())?;
            self.time.add_final(fraction);
        } else {
            let point = scanner.skip('.');
            if self.zone.expects(value) {
                self.zone.minute = Some(value);
            } else if self.time.expects(value) {
                self.time.add_final(value);
                let next = scanner.next;
                let ends =
                    matches!(next, Token::End | Token::Space | Token::Word { z: true, .. }) || next.sign().is_some();
                if !ends {
                    return None;
                }
            } else {
                self.day.add(value)?;
                if !point || scanner.next == Token::Symbol('-') {
                    scanner.skip('-');
                }
            }
        }
        Some(())
    }
    /// What follows the sign of a UTC offset: `h`, `hh`, `hmm`, `hhmm`, or `hh:mm`.
    fn offset(&mut self) -> Option<()> {
        let (mut value, mut length) = (0, 0);
        if let Token::Number { value: number, length: digits } = self.scanner.next {
            (value, length) = (number, digits);
            self.scanner.take();
        }
        (self.zone.hour, self.zone.minute) = match length {
            _ if self.scanner.next == Token::Symbol(':') => (Some(value), None),
            1 | 2 => (Some(value), Some(0)),
            3 | 4 => (Some(value / 100), Some(value % 100)),
            _ => return None,
        };
        Some(())
    }
    /// The standard format. Returns the first token that is not part of it.
    fn iso(&mut self) -> Option<Token> {
        let scanner = &mut self.scanner;
        if let Some(sign) = scanner.next.sign() {
            let token = scanner.take();
            match scanner.next.fixed(6) {
                Some(year) if sign > 0 || year != 0 => {
                    scanner.take();
                    self.day.add(sign * year)?;
                }
                Some(_) => {
                    scanner.take();
                    return Some(token);
                }
                None => return Some(token),
            }
        } else if let Some(year) = scanner.next.fixed(4) {
            scanner.take();
            self.day.add(year)?;
        } else {
            return Some(scanner.take());
        }
        for valid in [is_month, is_day] {
            if !scanner.skip('-') {
                break;
            }
            match scanner.next.fixed(2) {
                Some(value) if valid(value) => self.day.add(value)?,
                _ => return Some(scanner.take()),
            }
            scanner.take();
        }
        if !matches!(scanner.next, Token::Word { word: Word::TimeSeparator, .. }) {
            if scanner.next != Token::End {
                return Some(scanner.take());
            }
        } else {
            scanner.take();
            self.iso_time()?;
        }
        if self.zone.hour.is_none() && self.time.is_empty() {
            self.zone.set(0);
        }
        self.day.iso = true;
        Some(Token::End)
    }
    fn iso_time(&mut self) -> Option<()> {
        let scanner = &mut self.scanner;
        let two = |scanner: &mut Scanner, max: i64| scanner.take().fixed(2).filter(|value| *value <= max);
        let hour = two(scanner, 24)?;
        let max = if hour == 24 { 0 } else { 59 };
        self.time.add(hour)?;
        scanner.skip(':').then_some(())?;
        self.time.add(two(scanner, max)?)?;
        if scanner.skip(':') {
            self.time.add(two(scanner, max)?)?;
            if scanner.skip('.') {
                let fraction = scanner.take();
                if matches!(fraction, Token::Number { value, .. } if hour == 24 && value > 0) {
                    return None;
                }
                self.time.add(milliseconds(fraction)?)?;
            }
        }
        if matches!(scanner.next, Token::Word { z: true, .. }) {
            scanner.take();
            self.zone.set(0);
        } else if let Some(sign) = scanner.next.sign() {
            scanner.take();
            self.zone.sign = Some(sign);
            let (hour, minute) = if let Some(both) = scanner.next.fixed(4) {
                scanner.take();
                (both / 100, both % 100)
            } else {
                let hour = two(scanner, 23)?;
                scanner.skip(':').then_some(())?;
                (hour, two(scanner, 59)?)
            };
            if hour > 23 || minute > 59 {
                return None;
            }
            (self.zone.hour, self.zone.minute) = (Some(hour), Some(minute));
        }
        (scanner.next == Token::End).then_some(())
    }
}
