//! Runs internal text functions on JSON lines from stdin, for comparison with the Node libraries
//! by the scripts in `tools/parity`.

use dispatch::imap::message::{Address, Parameters, Part, Row};
use dispatch::imap::parse::{parse, Token};
use serde_json::{json, Value};
use std::io::BufRead;

fn tree(token: &Token) -> Value {
    match token {
        Token::Nil => Value::Null,
        Token::List(items) => items.iter().map(tree).collect(),
        Token::Atom { text, section: Some(section) } => {
            json!({ "value": text, "section": section.iter().map(tree).collect::<Value>() })
        }
        other => json!({ "value": other.text() }),
    }
}
fn part(part: &Part) -> Value {
    let map = |parameters: &Parameters| -> Value {
        parameters.iter().map(|(key, value)| (key.clone(), json!(value))).collect::<serde_json::Map<_, _>>().into()
    };
    json!({ "part": part.part, "type": part.kind, "parameters": map(&part.parameters), "id": part.id, "encoding": part.encoding,
        "size": part.size, "disposition": part.disposition, "dispositionParameters": map(&part.disposition_parameters),
        "children": part.children.iter().map(self::part).collect::<Value>() })
}
fn response(request: &Value) -> Value {
    let bytes = |value: &Value| dispatch::mime::words::base64(value.as_str().unwrap_or_default());
    let literals = request["literals"].as_array().into_iter().flatten().map(bytes).collect();
    let Ok(response) = parse(&bytes(&request["line"]), literals, 4096) else { return Value::Null };
    if response.numbered().is_none_or(|word| !word.eq_ignore_ascii_case("FETCH")) {
        return json!({ "tag": response.tag, "command": response.command, "text": response.text,
            "attributes": response.attributes.iter().map(tree).collect::<Value>() });
    }
    let row = Row::read(&response);
    let addresses =
        |list: &[Address]| -> Value { list.iter().map(|entry| json!([entry.name, entry.address])).collect() };
    json!({ "uid": row.uid, "flags": row.flags, "date": row.internal_date,
        "headers": row.headers.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        "parts": row.parts.iter().map(|(key, value)| (key, String::from_utf8_lossy(value))).collect::<std::collections::BTreeMap<_, _>>(),
        "structure": row.structure.as_ref().map(part),
        "envelope": row.envelope.map(|envelope| json!({ "date": envelope.date, "subject": envelope.subject,
            "from": addresses(&envelope.from), "replyTo": addresses(&envelope.reply_to), "to": addresses(&envelope.to),
            "cc": addresses(&envelope.cc), "inReplyTo": envelope.in_reply_to, "messageId": envelope.message_id })) })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.expect("readable input")).expect("JSON input");
        let input = request["input"].as_str().unwrap_or_default().to_owned();
        let output = match request["op"].as_str() {
            Some("html") => json!(dispatch::retrieval::html::to_text(input, 4 << 20).await),
            Some("words") => json!(dispatch::mime::words::decode_words(&input)),
            Some("mime") => {
                let text = |key: &str| request[key].as_str();
                let list =
                    |key: &str| request[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                json!(dispatch::mime::compose::compose(&dispatch::mime::compose::Message {
                    from: text("from").unwrap_or_default(),
                    to: list("to"),
                    cc: list("cc"),
                    bcc: list("bcc"),
                    subject: text("subject").unwrap_or_default(),
                    text: text("text"),
                    html: text("html"),
                    message_id: text("messageId").unwrap_or_default(),
                    in_reply_to: text("inReplyTo"),
                    references: list("references"),
                    date: 1_700_000_000_000,
                    boundary: "=_boundary",
                }))
            }
            Some("address") => {
                let entries = dispatch::mime::address::mailboxes(&input).into_iter();
                entries.map(|entry| json!([entry.name, entry.address])).collect()
            }
            Some("date") => json!(dispatch::js::date_parser::parse(&input)),
            Some("charset") => {
                let bytes = dispatch::mime::words::base64(&input);
                json!(dispatch::mime::charset::decode(&bytes, request["charset"].as_str().unwrap_or_default()))
            }
            Some("response") => response(&request),
            Some("path") => json!([dispatch::imap::path::encode(&input), dispatch::imap::path::decode(&input)]),
            other => panic!("unknown operation {other:?}"),
        };
        println!("{output}");
    }
}
