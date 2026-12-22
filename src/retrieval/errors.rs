use serde_json::{json, Value};

macro_rules! error_codes {
    ($($code:ident = $name:literal => $exit:literal,)*) => {
        /// Stable machine codes; never expose provider errors.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ErrorCode { $($code,)* }
        impl ErrorCode {
            pub const ALL: &'static [ErrorCode] = &[$(ErrorCode::$code,)*];
            pub fn name(self) -> &'static str {
                match self { $(ErrorCode::$code => $name,)* }
            }
            /// Process exit status.
            pub fn status(self) -> i32 {
                match self { $(ErrorCode::$code => $exit,)* }
            }
        }
    };
}
error_codes! {
    InvalidArgument = "INVALID_ARGUMENT" => 2,
    InvalidCursor = "INVALID_CURSOR" => 2,
    InvalidReference = "INVALID_REFERENCE" => 2,
    StaleReference = "STALE_REFERENCE" => 2,
    UnsupportedQuery = "UNSUPPORTED_QUERY" => 2,
    InteractiveRequired = "INTERACTIVE_REQUIRED" => 2,
    AccountNotConfigured = "ACCOUNT_NOT_CONFIGURED" => 3,
    InvalidConfig = "INVALID_CONFIG" => 3,
    ConfigMigrationRequired = "CONFIG_MIGRATION_REQUIRED" => 3,
    AuthRequired = "AUTH_REQUIRED" => 3,
    AuthFailed = "AUTH_FAILED" => 3,
    CapabilityDisabled = "CAPABILITY_DISABLED" => 3,
    SenderNotAllowed = "SENDER_NOT_ALLOWED" => 3,
    PolicyDenied = "POLICY_DENIED" => 3,
    MailboxNotFound = "MAILBOX_NOT_FOUND" => 4,
    MessageNotFound = "MESSAGE_NOT_FOUND" => 4,
    RequestNotFound = "REQUEST_NOT_FOUND" => 4,
    NetworkError = "NETWORK_ERROR" => 5,
    Timeout = "TIMEOUT" => 5,
    RateLimited = "RATE_LIMITED" => 5,
    BudgetExceeded = "BUDGET_EXCEEDED" => 5,
    InvalidPayload = "INVALID_PAYLOAD" => 2,
    RequestIdConflict = "REQUEST_ID_CONFLICT" => 2,
    RequestInProgress = "REQUEST_IN_PROGRESS" => 8,
    MoveUnknown = "MOVE_UNKNOWN" => 7,
    MoveUnsupported = "MOVE_UNSUPPORTED" => 3,
    DestinationAmbiguous = "DESTINATION_AMBIGUOUS" => 3,
    SubmissionRejected = "SUBMISSION_REJECTED" => 6,
    SubmissionPartial = "SUBMISSION_PARTIAL" => 6,
    SubmissionUnknown = "SUBMISSION_UNKNOWN" => 7,
    Cancelled = "CANCELLED" => 130,
    InternalError = "INTERNAL_ERROR" => 1,
}

pub type Result<T, E = ErrorCode> = std::result::Result<T, E>;

impl ErrorCode {
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|code| code.name() == name)
    }
    pub fn message(self) -> String {
        self.name().to_lowercase().replace('_', " ")
    }
    pub fn retryable(self) -> bool {
        matches!(self, ErrorCode::NetworkError | ErrorCode::Timeout | ErrorCode::RateLimited)
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}
impl std::error::Error for ErrorCode {}

/// The JSON envelope for a failure. The code decides everything in it, so nothing can leak.
pub fn failure(code: ErrorCode) -> Value {
    json!({ "schemaVersion": 1, "ok": false,
        "error": { "code": code.name(), "message": code.message(), "retryable": code.retryable() } })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
}

pub fn exit_code(code: ErrorCode, signal: Option<Signal>) -> i32 {
    if code == ErrorCode::Cancelled && signal == Some(Signal::Terminate) {
        143
    } else {
        code.status()
    }
}
