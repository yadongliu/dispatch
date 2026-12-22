//! Runtime schemas: one definition validates a value and publishes its JSON Schema.
//!
//! Objects are strict, output keys follow the declared order, and defaults are applied on output.
//! Failures carry no detail, so rejected input can never reach an error message.

use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::{Arc, OnceLock};

pub struct Invalid;
type Parsed = Result<Value, Invalid>;

const SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Clone)]
pub struct Schema(Arc<Node>);

#[derive(Clone)]
struct Node {
    kind: Kind,
    description: Option<&'static str>,
}

#[derive(Clone)]
enum Kind {
    Text(Text),
    Integer(Integer),
    Boolean,
    Null,
    Never,
    Literal(Value),
    Enum(Vec<&'static str>),
    Object(Vec<(&'static str, Schema)>),
    Array { item: Schema, min: Option<usize>, max: Option<usize> },
    Tuple(Vec<Schema>),
    Union { options: Vec<Schema>, exclusive: bool },
    Optional(Schema),
    Nullable(Schema),
    Default(Schema, Value),
}

#[derive(Clone, Default)]
struct Text {
    min: Option<usize>,
    max: Option<usize>,
    format: Option<Format>,
    patterns: Vec<Pattern>,
}

#[derive(Clone, Copy, Default)]
struct Integer {
    min: Option<i64>,
    above: Option<i64>,
    max: Option<i64>,
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Email,
    Ipv6,
    Date,
    DateTime { offset: bool },
}

/// A pattern published in JavaScript syntax and matched with JavaScript semantics.
#[derive(Clone)]
struct Pattern {
    source: &'static str,
    compiled: Arc<OnceLock<Regex>>,
}

impl Pattern {
    fn new(source: &'static str) -> Self {
        Self { source, compiled: Arc::default() }
    }
    fn is_match(&self, text: &str) -> bool {
        self.compiled.get_or_init(|| Regex::new(&translate(self.source)).expect("schema pattern")).is_match(text)
    }
}

/// `\d` is ASCII and `\s` includes U+FEFF but not U+0085 in JavaScript.
fn translate(source: &str) -> String {
    source
        .replace("\\d", "[0-9]")
        .replace("\\s", "[\\x09-\\x0d\\x20\\u{a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}]")
        .replace("\\u0000", "\\x00")
}

const EMAIL: &str =
    r"^(?:[A-Za-z0-9_'+\-]+\.)*[A-Za-z0-9_'+\-]*[A-Za-z0-9_+-]@(?:[A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$";
const IPV6: &str = "^(([0-9a-fA-F]{1,4}:){7}[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,7}:|([0-9a-fA-F]{1,4}:){1,6}:[0-9a-fA-F]{1,4}|([0-9a-fA-F]{1,4}:){1,5}(:[0-9a-fA-F]{1,4}){1,2}|([0-9a-fA-F]{1,4}:){1,4}(:[0-9a-fA-F]{1,4}){1,3}|([0-9a-fA-F]{1,4}:){1,3}(:[0-9a-fA-F]{1,4}){1,4}|([0-9a-fA-F]{1,4}:){1,2}(:[0-9a-fA-F]{1,4}){1,5}|[0-9a-fA-F]{1,4}:((:[0-9a-fA-F]{1,4}){1,6})|:((:[0-9a-fA-F]{1,4}){1,7}|:))$";
macro_rules! date_source {
    () => {
        r"(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))"
    };
}
const DATE: &str = concat!("^", date_source!(), "$");
const TIME: &str = concat!("^", date_source!(), r"T(?:(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z))$");
const OFFSET_TIME: &str = concat!(
    "^",
    date_source!(),
    r"T(?:(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|([+-](?:[01]\d|2[0-3]):[0-5]\d)))$"
);

impl Format {
    fn name(self) -> &'static str {
        match self {
            Format::Email => "email",
            Format::Ipv6 => "ipv6",
            Format::Date => "date",
            Format::DateTime { .. } => "date-time",
        }
    }
    fn source(self) -> &'static str {
        match self {
            Format::Email => EMAIL,
            Format::Ipv6 => IPV6,
            Format::Date => DATE,
            Format::DateTime { offset: false } => TIME,
            Format::DateTime { offset: true } => OFFSET_TIME,
        }
    }
    fn is_match(self, text: &str) -> bool {
        static COMPILED: [OnceLock<Regex>; 4] = [const { OnceLock::new() }; 4];
        let slot = match self {
            // The published pattern omits embedded IPv4 addresses, which validation accepts.
            Format::Ipv6 => return text.parse::<std::net::Ipv6Addr>().is_ok(),
            Format::Email => 0,
            Format::Date => 1,
            Format::DateTime { offset: false } => 2,
            Format::DateTime { offset: true } => 3,
        };
        COMPILED[slot].get_or_init(|| Regex::new(&translate(self.source())).expect("format pattern")).is_match(text)
    }
}

/// Length in UTF-16 code units, which is what published `maxLength` bounds have always counted.
pub fn js_length(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Io {
    Input,
    Output,
}

fn new(kind: Kind) -> Schema {
    Schema(Arc::new(Node { kind, description: None }))
}
fn text(text: Text) -> Schema {
    new(Kind::Text(text))
}
pub fn string() -> Schema {
    text(Text::default())
}
fn formatted(format: Format) -> Schema {
    text(Text { format: Some(format), ..Text::default() })
}
pub fn email() -> Schema {
    formatted(Format::Email)
}
pub fn ipv6() -> Schema {
    formatted(Format::Ipv6)
}
pub fn iso_date() -> Schema {
    formatted(Format::Date)
}
pub fn iso_datetime(offset: bool) -> Schema {
    formatted(Format::DateTime { offset })
}
pub fn integer() -> Schema {
    new(Kind::Integer(Integer::default()))
}
pub fn boolean() -> Schema {
    new(Kind::Boolean)
}
pub fn null() -> Schema {
    new(Kind::Null)
}
pub fn never() -> Schema {
    new(Kind::Never)
}
pub fn literal(value: impl Into<Value>) -> Schema {
    new(Kind::Literal(value.into()))
}
pub fn one_of(values: &[&'static str]) -> Schema {
    new(Kind::Enum(values.to_vec()))
}
pub fn object<const N: usize>(fields: [(&'static str, Schema); N]) -> Schema {
    new(Kind::Object(fields.into()))
}
pub fn object_from(fields: Vec<(&'static str, Schema)>) -> Schema {
    new(Kind::Object(fields))
}
pub fn array(item: Schema) -> Schema {
    new(Kind::Array { item, min: None, max: None })
}
pub fn tuple<const N: usize>(items: [Schema; N]) -> Schema {
    new(Kind::Tuple(items.into()))
}
pub fn union<const N: usize>(options: [Schema; N]) -> Schema {
    new(Kind::Union { options: options.into(), exclusive: false })
}
/// Options must differ in one literal field, so at most one can match.
pub fn discriminated<const N: usize>(options: [Schema; N]) -> Schema {
    new(Kind::Union { options: options.into(), exclusive: true })
}

impl Schema {
    fn map(&self, change: impl FnOnce(&mut Node)) -> Self {
        let mut node = (*self.0).clone();
        change(&mut node);
        Self(Arc::new(node))
    }
    pub fn min(&self, value: i64) -> Self {
        self.map(|node| match &mut node.kind {
            Kind::Text(text) => text.min = Some(value as usize),
            Kind::Integer(number) => number.min = Some(value),
            Kind::Array { min, .. } => *min = Some(value as usize),
            _ => unreachable!("min on an unsized schema"),
        })
    }
    pub fn max(&self, value: i64) -> Self {
        self.map(|node| match &mut node.kind {
            Kind::Text(text) => text.max = Some(value as usize),
            Kind::Integer(number) => number.max = Some(value),
            Kind::Array { max, .. } => *max = Some(value as usize),
            _ => unreachable!("max on an unsized schema"),
        })
    }
    pub fn positive(&self) -> Self {
        self.map(|node| match &mut node.kind {
            Kind::Integer(number) => number.above = Some(0),
            _ => unreachable!("positive on a non-number"),
        })
    }
    pub fn regex(&self, source: &'static str) -> Self {
        self.map(|node| match &mut node.kind {
            Kind::Text(text) => text.patterns.push(Pattern::new(source)),
            _ => unreachable!("regex on a non-string"),
        })
    }
    pub fn optional(&self) -> Self {
        new(Kind::Optional(self.clone()))
    }
    pub fn nullable(&self) -> Self {
        new(Kind::Nullable(self.clone()))
    }
    pub fn default(&self, value: impl Into<Value>) -> Self {
        new(Kind::Default(self.clone(), value.into()))
    }
    pub fn describe(&self, description: &'static str) -> Self {
        self.map(|node| node.description = Some(description))
    }
    fn fields(&self) -> &Vec<(&'static str, Schema)> {
        match &self.0.kind {
            Kind::Object(fields) => fields,
            _ => unreachable!("object operation on another schema"),
        }
    }
    /// Replaces fields in place and appends new ones.
    pub fn extend<const N: usize>(&self, added: [(&'static str, Schema); N]) -> Self {
        let mut fields = self.fields().clone();
        for (name, schema) in added {
            match fields.iter_mut().find(|field| field.0 == name) {
                Some(field) => field.1 = schema,
                None => fields.push((name, schema)),
            }
        }
        object_from(fields)
    }
    pub fn omit(&self, names: &[&str]) -> Self {
        object_from(self.fields().iter().filter(|field| !names.contains(&field.0)).cloned().collect())
    }
    pub fn field(&self, name: &str) -> Self {
        self.fields().iter().find(|field| field.0 == name).expect("declared field").1.clone()
    }

    pub fn accepts(&self, value: &Value) -> bool {
        self.parse(value).is_ok()
    }

    /// Returns the normalized value: declared key order, defaults filled in, integers as integers.
    pub fn parse(&self, value: &Value) -> Parsed {
        match &self.0.kind {
            Kind::Text(rules) => {
                let text = value.as_str().ok_or(Invalid)?;
                let length = if rules.min.is_some() || rules.max.is_some() { js_length(text) } else { 0 };
                let valid = rules.min.is_none_or(|min| length >= min)
                    && rules.max.is_none_or(|max| length <= max)
                    && rules.format.is_none_or(|format| format.is_match(text))
                    && rules.patterns.iter().all(|pattern| pattern.is_match(text));
                valid.then(|| value.clone()).ok_or(Invalid)
            }
            Kind::Integer(rules) => {
                let number = as_safe_integer(value).ok_or(Invalid)?;
                let valid = rules.min.is_none_or(|min| number >= min)
                    && rules.above.is_none_or(|above| number > above)
                    && rules.max.is_none_or(|max| number <= max);
                valid.then(|| number.into()).ok_or(Invalid)
            }
            Kind::Boolean => value.is_boolean().then(|| value.clone()).ok_or(Invalid),
            Kind::Null => value.is_null().then_some(Value::Null).ok_or(Invalid),
            Kind::Never => Err(Invalid),
            Kind::Literal(expected) => {
                let equal = match expected.as_i64() {
                    Some(number) => as_safe_integer(value) == Some(number),
                    None => value == expected,
                };
                equal.then(|| expected.clone()).ok_or(Invalid)
            }
            Kind::Enum(values) => {
                let text = value.as_str().ok_or(Invalid)?;
                values.contains(&text).then(|| value.clone()).ok_or(Invalid)
            }
            Kind::Object(fields) => {
                let input = value.as_object().ok_or(Invalid)?;
                if input.keys().any(|key| !fields.iter().any(|field| field.0 == key)) {
                    return Err(Invalid);
                }
                let mut output = Map::new();
                for (name, schema) in fields {
                    match (input.get(*name), &schema.0.kind) {
                        (Some(value), _) => output.insert((*name).into(), schema.parse(value)?),
                        (None, Kind::Optional(_)) => None,
                        (None, Kind::Default(_, default)) => output.insert((*name).into(), default.clone()),
                        (None, _) => return Err(Invalid),
                    };
                }
                Ok(Value::Object(output))
            }
            Kind::Array { item, min, max } => {
                let items = value.as_array().ok_or(Invalid)?;
                if min.is_some_and(|min| items.len() < min) || max.is_some_and(|max| items.len() > max) {
                    return Err(Invalid);
                }
                items.iter().map(|value| item.parse(value)).collect::<Result<Vec<_>, _>>().map(Value::Array)
            }
            Kind::Tuple(schemas) => {
                let items = value.as_array().filter(|items| items.len() == schemas.len()).ok_or(Invalid)?;
                let parsed = schemas.iter().zip(items).map(|(schema, value)| schema.parse(value));
                parsed.collect::<Result<Vec<_>, _>>().map(Value::Array)
            }
            Kind::Union { options, .. } => options.iter().find_map(|option| option.parse(value).ok()).ok_or(Invalid),
            Kind::Optional(inner) | Kind::Default(inner, _) => inner.parse(value),
            Kind::Nullable(inner) => {
                if value.is_null() {
                    Ok(Value::Null)
                } else {
                    inner.parse(value)
                }
            }
        }
    }

    /// A JSON Schema document for draft 2020-12.
    pub fn publish(&self, io: Io) -> Value {
        let mut document = Map::new();
        document.insert("$schema".into(), "https://json-schema.org/draft/2020-12/schema".into());
        document.extend(self.describe_as(io));
        Value::Object(document)
    }

    fn describe_as(&self, io: Io) -> Map<String, Value> {
        let nested = |schema: &Schema| Value::Object(schema.describe_as(io));
        let mut out = Map::new();
        let described = self.0.description.map(|text| ("description".to_owned(), Value::from(text)));
        // Zod writes a wrapper's description before the wrapped schema, and any other after it.
        let wrapper = matches!(self.0.kind, Kind::Optional(_) | Kind::Default(..));
        if wrapper {
            out.extend(described.clone());
        }
        let mut set = |key: &str, value: Value| {
            out.insert(key.into(), value);
        };
        match &self.0.kind {
            Kind::Text(rules) => {
                set("type", "string".into());
                if let Some(min) = rules.min {
                    set("minLength", min.into());
                }
                if let Some(max) = rules.max {
                    set("maxLength", max.into());
                }
                let mut sources: Vec<_> = rules.patterns.iter().map(|pattern| pattern.source).collect();
                if let Some(format) = rules.format {
                    set("format", format.name().into());
                    sources.insert(0, format.source());
                }
                match sources[..] {
                    [] => {}
                    [source] => set("pattern", source.into()),
                    _ => set("allOf", sources.iter().map(|source| json!({ "pattern": source })).collect()),
                }
            }
            Kind::Integer(rules) => {
                set("type", "integer".into());
                match rules.above {
                    Some(above) => set("exclusiveMinimum", above.into()),
                    None => set("minimum", rules.min.unwrap_or(-SAFE_INTEGER).into()),
                }
                set("maximum", rules.max.unwrap_or(SAFE_INTEGER).into());
            }
            Kind::Boolean => set("type", "boolean".into()),
            Kind::Null => set("type", "null".into()),
            Kind::Never => set("not", json!({})),
            Kind::Literal(value) => {
                let kind = match value {
                    Value::String(_) => "string",
                    Value::Bool(_) => "boolean",
                    _ => "number",
                };
                set("type", kind.into());
                set("const", value.clone());
            }
            Kind::Enum(values) => {
                set("type", "string".into());
                set("enum", values.iter().copied().collect());
            }
            Kind::Object(fields) => {
                set("type", "object".into());
                set("properties", fields.iter().map(|(name, schema)| (name.to_string(), nested(schema))).collect());
                let required: Vec<Value> = fields
                    .iter()
                    .filter(|(_, schema)| match schema.0.kind {
                        Kind::Optional(_) => false,
                        Kind::Default(..) => io == Io::Output,
                        _ => true,
                    })
                    .map(|(name, _)| (*name).into())
                    .collect();
                if !required.is_empty() {
                    set("required", required.into());
                }
                set("additionalProperties", false.into());
            }
            Kind::Array { item, min, max } => {
                if let Some(min) = min {
                    set("minItems", (*min).into());
                }
                if let Some(max) = max {
                    set("maxItems", (*max).into());
                }
                set("type", "array".into());
                set("items", nested(item));
            }
            Kind::Tuple(items) => {
                set("type", "array".into());
                set("prefixItems", items.iter().map(nested).collect());
                set("items", false.into());
                set("minItems", items.len().into());
                set("maxItems", items.len().into());
            }
            Kind::Union { options, exclusive } => {
                set(if *exclusive { "oneOf" } else { "anyOf" }, options.iter().map(nested).collect());
            }
            Kind::Optional(inner) => {
                for (key, value) in inner.describe_as(io) {
                    out.insert(key, value);
                }
            }
            Kind::Nullable(inner) => {
                let inner = inner.describe_as(io);
                match (inner.len(), inner.get("type")) {
                    (1, Some(name)) => set("type", json!([name, "null"])),
                    _ => set("anyOf", json!([inner, { "type": "null" }])),
                }
            }
            Kind::Default(inner, value) => {
                set("default", value.clone());
                for (key, value) in inner.describe_as(io) {
                    out.insert(key, value);
                }
            }
        }
        if !wrapper {
            out.extend(described);
        }
        out
    }
}

/// JSON integers however they are written: `1`, `1.0`, and `1e0` are one value.
fn as_safe_integer(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    let integer = match number.as_i64() {
        Some(integer) => integer,
        None => {
            let float = number.as_f64()?;
            if float.fract() != 0.0 || float.abs() > SAFE_INTEGER as f64 {
                return None;
            }
            float as i64
        }
    };
    (integer.abs() <= SAFE_INTEGER).then_some(integer)
}
