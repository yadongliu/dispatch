//! Command-line parsing and help text with the rules and layout of the commander package.

use crate::retrieval::errors::{ErrorCode, Result};
use serde_json::{Map, Value};

pub enum Takes {
    Nothing,
    Text,
    Integer,
    /// The value used when none follows.
    OptionalInteger(i64),
}
pub struct Opt {
    /// As shown in help, starting with the long flag.
    pub flags: &'static str,
    pub description: String,
    pub takes: Takes,
    pub required: bool,
}
impl Opt {
    fn long(&self) -> &'static str {
        self.flags.split(' ').next().unwrap_or_default()
    }
    fn parse(&self, value: Option<&str>) -> Result<Value> {
        Ok(match (&self.takes, value) {
            (Takes::Nothing, _) => true.into(),
            (Takes::Text, value) => value.unwrap_or_default().into(),
            (Takes::OptionalInteger(preset), None) => (*preset).into(),
            (Takes::Integer | Takes::OptionalInteger(_), value) => integer(value.unwrap_or_default())?.into(),
        })
    }
}
/// Digits only, up to the largest integer that JSON readers keep exact.
pub fn integer(text: &str) -> Result<i64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let value = text.parse().ok().filter(|value| digits && *value < 1 << 53);
    value.ok_or(ErrorCode::InvalidArgument)
}

pub struct Command<A> {
    pub name: &'static str,
    pub description: String,
    pub options: Vec<Opt>,
    pub commands: Vec<Command<A>>,
    /// Shown below the generated help.
    pub notes: String,
    /// Commands without one only group others.
    pub action: Option<A>,
}
impl<A> Command<A> {
    pub fn new(name: &'static str, description: impl Into<String>) -> Self {
        let (options, commands) = (vec![], vec![]);
        Self { name, description: description.into(), options, commands, notes: String::new(), action: None }
    }
    pub fn action(mut self, action: A) -> Self {
        self.action = Some(action);
        self
    }
    fn add(mut self, flags: &'static str, description: impl Into<String>, takes: Takes, required: bool) -> Self {
        self.options.push(Opt { flags, description: description.into(), takes, required });
        self
    }
    pub fn flag(self, flags: &'static str, description: &str) -> Self {
        self.add(flags, description, Takes::Nothing, false)
    }
    pub fn text(self, flags: &'static str, description: &str) -> Self {
        self.add(flags, description, Takes::Text, false)
    }
    pub fn required(self, flags: &'static str, description: &str) -> Self {
        self.add(flags, description, Takes::Text, true)
    }
    pub fn integer(self, flags: &'static str, description: String) -> Self {
        self.add(flags, description, Takes::Integer, false)
    }
    pub fn optional_integer(self, flags: &'static str, description: String, preset: i64) -> Self {
        self.add(flags, format!("{description} (preset: {preset})"), Takes::OptionalInteger(preset), false)
    }
    pub fn notes(mut self, notes: impl Into<String>) -> Self {
        self.notes = notes.into();
        self
    }
    pub fn command(mut self, command: Command<A>) -> Self {
        self.commands.push(command);
        self
    }

    fn find(&self, name: &str) -> Option<&Command<A>> {
        self.commands.iter().find(|command| command.name == name)
    }
    fn option(&self, flag: &str) -> Option<&Opt> {
        self.options.iter().find(|option| option.long() == flag)
    }
}

/// Values by long flag, without the dashes.
#[derive(Default)]
pub struct Options(Map<String, Value>);
impl Options {
    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
    pub fn text(&self, name: &str) -> Option<&str> {
        self.0.get(name)?.as_str()
    }
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }
}

pub enum Parsed<'a, A> {
    Run(&'a A, Options),
    Help(String),
}

fn is_option(arg: &str) -> bool {
    arg.len() > 1 && arg.starts_with('-')
}
fn is_negative_number(arg: &str) -> bool {
    let Some(number) = arg.strip_prefix('-') else { return false };
    let (mantissa, exponent) = match number.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (number, None),
    };
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let (whole, fraction) = mantissa.split_once('.').map_or(("", mantissa), |(whole, fraction)| (whole, fraction));
    let exponent = exponent.map(|text| text.strip_prefix(['+', '-']).unwrap_or(text));
    digits(whole)
        && !fraction.is_empty()
        && digits(fraction)
        && exponent.is_none_or(|text| !text.is_empty() && digits(text))
}

/// Takes the options this command knows. What follows an unknown option may belong to a subcommand.
fn take_options<A>(command: &Command<A>, args: Vec<String>, options: &mut Options) -> Result<[Vec<String>; 2]> {
    let (mut operands, mut unknown) = (vec![], vec![]);
    let mut args = args.into_iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            if unknown.is_empty() {
                operands.extend(args);
            } else {
                unknown.push(arg);
                unknown.extend(args);
            }
            break;
        }
        if is_option(&arg) {
            if let Some(option) = command.option(&arg) {
                let value = match option.takes {
                    Takes::Nothing => None,
                    Takes::OptionalInteger(_) => args.next_if(|next| !is_option(next) || is_negative_number(next)),
                    Takes::Text | Takes::Integer => Some(args.next().ok_or(ErrorCode::InvalidArgument)?),
                };
                options.0.insert(option.long()[2..].into(), option.parse(value.as_deref())?);
                continue;
            }
        }
        if let Some((flag, value)) = arg.split_once('=').filter(|(flag, _)| flag.len() > 2 && flag.starts_with("--")) {
            if let Some(option) = command.option(flag).filter(|option| !matches!(option.takes, Takes::Nothing)) {
                options.0.insert(flag[2..].into(), option.parse(Some(value))?);
                continue;
            }
        }
        let leaf = command.commands.is_empty();
        if !unknown.is_empty() || (is_option(&arg) && !(leaf && is_negative_number(&arg))) {
            unknown.push(arg);
        } else {
            operands.push(arg);
        }
    }
    Ok([operands, unknown])
}

pub fn parse<A>(program: &Command<A>, args: Vec<String>, width: usize) -> Result<Parsed<'_, A>> {
    let mut path = vec![program];
    let mut options = Options::default();
    let (mut operands, mut unknown) = (vec![], args);
    loop {
        let command = path[path.len() - 1];
        let [more, rest] = take_options(command, unknown, &mut options)?;
        operands.extend(more);
        unknown = rest;
        if let Some(next) = operands.first().and_then(|name| command.find(name)) {
            operands.remove(0);
            path.push(next);
            continue;
        }
        let Some(action) = &command.action else {
            if operands.first().is_some_and(|name| name == "help") {
                return Ok(Parsed::Help(match operands.get(1).map(|name| command.find(name)) {
                    None => help(&path, width),
                    Some(Some(next)) => {
                        path.push(next);
                        help(&path, width)
                    }
                    // Commander writes this one to its error output, which the CLI leaves out.
                    Some(None) => String::new(),
                }));
            }
            if operands.is_empty() && unknown.is_empty() {
                return Ok(Parsed::Help(String::new()));
            }
            return if asks_for_help(&unknown) {
                Ok(Parsed::Help(help(&path, width)))
            } else {
                Err(ErrorCode::InvalidArgument)
            };
        };
        if asks_for_help(&unknown) {
            return Ok(Parsed::Help(help(&path, width)));
        }
        let missing = command.options.iter().any(|option| option.required && !options.has(&option.long()[2..]));
        if missing || !unknown.is_empty() || !operands.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        return Ok(Parsed::Run(action, options));
    }
}
fn asks_for_help(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "-h" || arg == "--help")
}

const MIN_WRAP_WIDTH: usize = 40;

fn wrap(text: &str, width: usize) -> String {
    if width < MIN_WRAP_WIDTH {
        return text.into();
    }
    let mut lines = vec![];
    let mut line = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let word = rest.find(|c| c != ' ').unwrap_or(rest.len());
        let end = rest[word..].find(' ').map_or(rest.len(), |at| word + at);
        if !line.is_empty() && line.chars().count() + rest[..end].chars().count() > width {
            lines.push(std::mem::take(&mut line));
            line.push_str(&rest[word..end]);
        } else {
            line.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    lines.push(line);
    lines.join("\n")
}
fn help<A>(path: &[&Command<A>], width: usize) -> String {
    let command = path[path.len() - 1];
    let mut options: Vec<_> =
        command.options.iter().map(|option| (option.flags.to_owned(), &*option.description)).collect();
    options.push(("-h, --help".into(), "display help for command"));
    let mut commands: Vec<_> = command
        .commands
        .iter()
        .map(|command| {
            let options = if command.options.is_empty() { "" } else { " [options]" };
            (format!("{}{options}", command.name), &*command.description)
        })
        .collect();
    if !commands.is_empty() {
        commands.push(("help [command]".into(), "display help for command"));
    }
    let column = options.iter().chain(&commands).map(|(term, _)| term.len()).max().unwrap_or_default();
    let item = |(term, description): &(String, &str)| {
        let indent = format!("\n{}", " ".repeat(column + 4));
        let description = wrap(description, width.saturating_sub(column + 4)).replace('\n', &indent);
        format!("  {term:column$}  {description}\n")
    };
    let names: Vec<_> = path.iter().map(|command| command.name).collect();
    let usage = if commands.is_empty() { "[options]" } else { "[options] [command]" };
    let mut text = format!("Usage: {} {usage}\n\n{}\n", names.join(" "), wrap(&command.description, width));
    for (title, items) in [("Options:", options), ("Commands:", commands)] {
        if !items.is_empty() {
            text.push_str(&format!("\n{title}\n{}", items.iter().map(item).collect::<String>()));
        }
    }
    if !command.notes.is_empty() {
        text.push_str(&format!("{}\n", command.notes));
    }
    text
}
