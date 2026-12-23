//! Questions on a terminal. Raw mode for the whole conversation prevents echo, including of pasted secrets.

use super::Interrupts;
use crate::js::number::is_space;
use crate::retrieval::errors::{ErrorCode, Result, Signal};
use crate::secrets::MAX_SECRET_BYTES;
use async_trait::async_trait;
use std::io::Write;
use std::time::Duration;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

type Check<'a> = &'a dyn Fn(&str) -> bool;
#[derive(Default)]
pub struct Question<'a> {
    pub default: Option<&'a str>,
    pub secret: bool,
    pub valid: Option<Check<'a>>,
}
/// Closing is dropping, which restores the terminal.
#[async_trait(?Send)]
pub trait Prompts {
    async fn ask(&mut self, label: &str, question: Question<'_>) -> Result<Zeroizing<String>>;
    fn write(&mut self, text: &str);
}

/// Whether a person can see prompts and answer them.
pub fn is_terminal() -> bool {
    // SAFETY: isatty only inspects the descriptor.
    unsafe { libc::isatty(0) == 1 && libc::isatty(2) == 1 }
}

#[derive(Debug, PartialEq)]
enum Key {
    Enter,
    Backspace,
    /// A letter pressed with Control.
    Control(char),
    Text(char),
}
#[derive(Default)]
enum State {
    #[default]
    Ground,
    Escape,
    /// ESC ESC, where the second one replaces the character after the first.
    EscapeTwice,
    /// Characters of a function key sequence so far.
    Sequence(String),
}
/// Turns terminal input into keys. Function keys are read as a whole and dropped.
#[derive(Default)]
struct Decoder {
    state: State,
    bytes: Zeroizing<Vec<u8>>,
}
impl Decoder {
    fn key(&mut self, c: char) -> Option<Key> {
        match std::mem::take(&mut self.state) {
            State::Ground => Some(match c {
                '\r' | '\n' => Key::Enter,
                '\u{8}' | '\u{7f}' => Key::Backspace,
                '\u{1b}' => {
                    self.state = State::Escape;
                    return None;
                }
                '\u{1}'..='\u{1a}' => Key::Control((c as u8 - 1 + b'a') as char),
                c if c.is_ascii_control() => return None,
                c => Key::Text(c),
            }),
            State::Escape if c == '\u{1b}' => {
                self.state = State::EscapeTwice;
                None
            }
            State::Escape | State::EscapeTwice => match c {
                '[' | 'O' => {
                    self.state = State::Sequence(c.into());
                    None
                }
                '\r' | '\n' => Some(Key::Enter),
                '\u{8}' | '\u{7f}' => Some(Key::Backspace),
                _ => None,
            },
            State::Sequence(mut sequence) => {
                let more = match &*sequence {
                    "O" => c.is_ascii_digit(),
                    "[" => c == '[' || c.is_ascii_digit(),
                    _ if sequence.starts_with('O') => false,
                    _ => c.is_ascii_digit() || (c == ';' && !sequence.contains(';')),
                };
                if more {
                    sequence.push(c);
                    self.state = State::Sequence(sequence);
                }
                None
            }
        }
    }
    fn feed(&mut self, bytes: &[u8]) -> Vec<Key> {
        self.bytes.extend_from_slice(bytes);
        let mut keys = vec![];
        loop {
            let (text, used) = match std::str::from_utf8(&self.bytes) {
                Ok(text) => (Zeroizing::new(text.to_owned()), self.bytes.len()),
                Err(error) => {
                    let valid = error.valid_up_to();
                    let mut text = Zeroizing::new(String::from_utf8_lossy(&self.bytes[..valid]).into_owned());
                    if error.error_len().is_some() {
                        text.push('\u{fffd}');
                    }
                    (text, valid + error.error_len().unwrap_or_default())
                }
            };
            self.bytes.drain(..used);
            keys.extend(text.chars().filter_map(|c| self.key(c)));
            // What is left is the start of a character.
            if used == 0 || self.bytes.is_empty() {
                return keys;
            }
        }
    }
    /// A lone Escape key looks like the start of a sequence until nothing follows it.
    fn waits_after_escape(&self) -> bool {
        matches!(self.state, State::Escape | State::EscapeTwice)
    }
}

/// Reads until the input ends or nobody listens. Control-C arrives as a key, since raw mode
/// suppresses the signal, and must also work while no question is open.
fn read_keys(keys: &mpsc::UnboundedSender<Vec<Key>>, interrupts: &Interrupts) {
    const ESCAPE_MS: libc::c_int = 500;
    let mut decoder = Decoder::default();
    let mut buffer = Zeroizing::new([0u8; 4096]);
    loop {
        if decoder.waits_after_escape() {
            let mut input = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid entry, borrowed for the call.
            if unsafe { libc::poll(&mut input, 1, ESCAPE_MS) } == 0 {
                decoder.state = State::Ground;
            }
        }
        // SAFETY: the buffer is valid for writes of its length.
        let size = unsafe { libc::read(0, buffer.as_mut_ptr().cast(), buffer.len()) };
        if size < 0 {
            match std::io::Error::last_os_error().kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                _ => return,
            }
        }
        if size == 0 {
            return;
        }
        let pressed = decoder.feed(&buffer[..size as usize]);
        if pressed.iter().any(|key| matches!(key, Key::Control('c' | 'd' | 'z'))) {
            interrupts.raise(Signal::Interrupt);
        }
        if keys.send(pressed).is_err() {
            return;
        }
    }
}

struct RawMode(libc::termios);
impl RawMode {
    fn enter() -> Result<Self> {
        let failed = |status: libc::c_int| if status == 0 { Ok(()) } else { Err(ErrorCode::InternalError) };
        let mut original = std::mem::MaybeUninit::uninit();
        // SAFETY: tcgetattr fills the structure when it returns zero, and it is read only then.
        let original = unsafe {
            failed(libc::tcgetattr(0, original.as_mut_ptr()))?;
            original.assume_init()
        };
        let mut raw = original;
        raw.c_iflag &= !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
        raw.c_oflag |= libc::ONLCR;
        raw.c_cflag |= libc::CS8;
        raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        // SAFETY: a valid structure, borrowed for the call.
        failed(unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) })?;
        Ok(Self(original))
    }
}
impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

pub struct TerminalPrompts {
    interrupts: Interrupts,
    keys: mpsc::UnboundedReceiver<Vec<Key>>,
    _raw: RawMode,
}
impl TerminalPrompts {
    pub fn open(interrupts: &Interrupts) -> Result<Self> {
        if !is_terminal() {
            return Err(ErrorCode::InteractiveRequired);
        }
        if interrupts.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let raw = RawMode::enter()?;
        let (sender, keys) = mpsc::unbounded_channel();
        let reader = interrupts.clone();
        std::thread::spawn(move || read_keys(&sender, &reader));
        Ok(Self { interrupts: interrupts.clone(), keys, _raw: raw })
    }
    async fn pressed(&mut self) -> Result<Vec<Key>> {
        tokio::select! {
            biased;
            () = self.interrupts.cancel.cancelled() => Err(ErrorCode::Cancelled),
            keys = self.keys.recv() => keys.ok_or(ErrorCode::Cancelled),
        }
    }
    async fn answer(&mut self, label: &str, question: &Question<'_>) -> Result<Zeroizing<String>> {
        let default = question.default.map(|value| format!(" [{value}]")).unwrap_or_default();
        let prompt = format!("{label}{default}: ");
        let most = if question.secret { MAX_SECRET_BYTES } else { 1024 };
        let shown = |text: &str| if question.secret { "*".repeat(text.chars().count()) } else { text.to_owned() };
        // Reserved so that a secret is never copied to a larger buffer.
        let mut value = Zeroizing::new(String::with_capacity(most));
        // Only keys pressed after the question count.
        while self.keys.try_recv().is_ok() {}
        self.write(&prompt);
        loop {
            for key in self.pressed().await? {
                match key {
                    Key::Enter => {
                        let trimmed = value.trim_matches(is_space);
                        let answer = match question.default {
                            _ if question.secret => &**value,
                            Some(default) if trimmed.is_empty() => default,
                            _ => trimmed,
                        };
                        if !answer.is_empty() && question.valid.is_none_or(|valid| valid(answer)) {
                            self.write("\n");
                            return Ok(Zeroizing::new(answer.to_owned()));
                        }
                        value.clear();
                        self.write("\nInvalid value; try again.\n");
                        self.write(&prompt);
                    }
                    Key::Backspace | Key::Control('u') => {
                        if key == Key::Backspace {
                            value.pop();
                        } else {
                            value.clear();
                        }
                        // Redraw only masks or printable text; never include a secret in terminal writes.
                        self.write(&format!("\r\u{1b}[2K{prompt}{}", shown(&value)));
                    }
                    Key::Control(_) => {}
                    Key::Text(c) => {
                        if matches!(c, '\u{80}'..='\u{9f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                            continue;
                        }
                        if value.len() + c.len_utf8() > most {
                            return Err(ErrorCode::InvalidArgument);
                        }
                        value.push(c);
                        self.write(&shown(c.encode_utf8(&mut [0; 4])));
                    }
                }
            }
        }
    }
}
#[async_trait(?Send)]
impl Prompts for TerminalPrompts {
    async fn ask(&mut self, label: &str, question: Question<'_>) -> Result<Zeroizing<String>> {
        if self.interrupts.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let answer = self.answer(label, &question).await;
        if answer.is_err() {
            self.write("\n");
        }
        answer
    }
    fn write(&mut self, text: &str) {
        let _ = std::io::stderr().write_all(text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(keys: &[Key]) -> String {
        let shown = keys.iter().map(|key| match key {
            Key::Enter => "<enter>".into(),
            Key::Backspace => "<back>".into(),
            Key::Control(c) => format!("<{c}>"),
            Key::Text(c) => c.to_string(),
        });
        shown.collect()
    }
    #[test]
    fn reads_text_and_drops_function_keys() {
        let mut decoder = Decoder::default();
        let input = "a\r\n\u{7f}\u{8}\u{3}\u{15}\u{1b}[A\u{1b}[1;5Cb\u{1b}[3~\u{1b}OPc\u{1b}O5Qd\u{1b}xe\u{1b}\u{3}f\u{1b}[[Ag\u{1b}\u{1b}[Bh";
        assert_eq!(text(&decoder.feed(input.as_bytes())), "a<enter><enter><back><back><c><u>bcdefgh");
        assert!(!decoder.waits_after_escape());
        decoder.feed(b"\x1b");
        assert!(decoder.waits_after_escape());
    }
    #[test]
    fn joins_characters_that_arrive_in_parts() {
        let mut decoder = Decoder::default();
        let bytes = "日é".as_bytes();
        let keys: Vec<_> = bytes.iter().flat_map(|byte| decoder.feed(&[*byte])).collect();
        assert_eq!(text(&keys), "日é");
        assert_eq!(text(&decoder.feed(b"\xff\xe6a")), "\u{fffd}\u{fffd}a");
    }
}
