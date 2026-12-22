use super::errors::ErrorCode;
use super::schemas::*;
use crate::accounts::schemas::*;
use crate::moves::schemas::*;
use crate::schema::{array, object, union, Io, Schema};
use crate::submission::schemas::*;
use serde_json::{json, Map, Value};

fn operations() -> Vec<(&'static str, Schema, Schema)> {
    let summary = || result_schema(ACCOUNT_SUMMARY.clone());
    vec![
        ("message.mark-read", READ_STATUS_INPUT.clone(), result_schema(READ_STATUS.clone())),
        ("message.mark-unread", READ_STATUS_INPUT.clone(), result_schema(READ_STATUS.clone())),
        ("message.archive", MOVE_INPUT.clone(), result_schema(MOVE_RECEIPT.clone())),
        ("message.trash", MOVE_INPUT.clone(), result_schema(MOVE_RECEIPT.clone())),
        ("message.prepare", PREPARE_INPUT.clone(), PREPARATION_RESULT.clone()),
        ("message.send", SEND_INPUT.clone(), SUBMISSION_RESULT.clone()),
        ("message.reply", REPLY_INPUT.clone(), union([REPLY_PREPARATION_RESULT.clone(), SUBMISSION_RESULT.clone()])),
        ("request.show", REQUEST_SHOW_INPUT.clone(), REQUEST_STATUS_RESULT.clone()),
        ("account.list", object([]), result_schema(array(ACCOUNT_SUMMARY.clone()))),
        ("account.show", object([("account", ACCOUNT_ID.clone())]), summary()),
        ("account.test", ACCOUNT_TEST_INPUT.clone(), summary()),
        ("account.bind-secret", ACCOUNT_BIND_INPUT.clone(), summary()),
        ("account.rename", ACCOUNT_RENAME_INPUT.clone(), summary()),
        ("account.update", ACCOUNT_UPDATE_INPUT.clone(), summary()),
        ("account.add", ACCOUNT_ADD_INPUT.clone(), summary()),
        ("folder.list", FOLDER_LIST_INPUT.clone(), mailbox_result_schema(array(FOLDER.clone()))),
        ("message.search", SEARCH_INPUT.clone(), mailbox_result_schema(SEARCH_PAGE.clone())),
        ("message.get", GET_INPUT.clone(), mailbox_result_schema(MESSAGE.clone())),
    ]
}

/// CLI availability and input/output contracts share the runtime schemas.
pub fn discovery() -> Value {
    let codes: Map<String, Value> =
        ErrorCode::ALL.iter().map(|code| (code.name().into(), code.status().into())).collect();
    let operations: Map<String, Value> = operations()
        .into_iter()
        .map(|(name, input, output)| {
            let entry =
                json!({ "available": true, "input": input.publish(Io::Input), "output": output.publish(Io::Output) });
            (name.to_owned(), entry)
        })
        .collect();
    json!({
        "schemaVersion": 1, "limits": limits::publish(), "submissionLimits": submission_limits::publish(),
        "errorCodes": codes, "operations": operations,
    })
}
