use crate::retrieval::schemas::{schemas, READ_STATUS_INPUT};
use crate::schema::{one_of, string};
use crate::submission::schemas::REQUEST_ID;

schemas! {
    MOVE_INPUT = READ_STATUS_INPUT.extend([("requestId", REQUEST_ID.clone())]);
    MOVE_IDENTITY = MOVE_INPUT.omit(&["timeoutMs"]).extend([("action", one_of(&["archive", "trash"]))]);
    MOVE_RECEIPT = MOVE_IDENTITY.extend([
        ("folder", string().min(1).max(1024)), ("destinationId", READ_STATUS_INPUT.field("id").nullable()),
    ]);
    MOVE_CLAIM = MOVE_IDENTITY.extend([("owner", string())]);
}
