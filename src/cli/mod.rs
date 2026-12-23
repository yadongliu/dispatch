//! The command line. Every command prints one result: a JSON envelope with --json, or text.

mod args;
mod input;
mod prompts;
mod render;
mod setup;

pub use prompts::{Prompts, Question};
pub use setup::{guided_setup, Setup};

use crate::accounts::schemas::{ACCOUNT_ADD_INPUT, ACCOUNT_BIND_INPUT, ACCOUNT_RENAME_INPUT, ACCOUNT_TEST_INPUT};
use crate::accounts::{AccountService, AdminOptions};
use crate::config::{resolve_config_root, AccountConfigRepository};
use crate::moves::service::{MoveAction, MoveService};
use crate::operation::{begin, CancellationToken, Context};
use crate::retrieval::discovery::discovery;
use crate::retrieval::errors::{exit_code, failure, ErrorCode, Result, Signal};
use crate::retrieval::schemas::{limits, success, validate, ACCOUNT_ID, TIMEOUT_MS};
use crate::retrieval::{ReadStatusService, RetrievalService};
use crate::submission::schemas::{submission_limits, REQUEST_ID, TIMEOUT_MS as SUBMISSION_TIMEOUT_MS};
use crate::submission::SubmissionService;
use args::{Command, Options, Parsed};
use prompts::{is_terminal, TerminalPrompts};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use tokio::signal::unix::{signal, SignalKind};

/// Cancels the running command, and keeps the first signal for the exit status.
#[derive(Clone, Default)]
pub struct Interrupts {
    pub cancel: CancellationToken,
    first: Arc<OnceLock<Signal>>,
}
impl Interrupts {
    pub fn raise(&self, signal: Signal) {
        let _ = self.first.set(signal);
        self.cancel.cancel();
    }
    async fn listen(self) {
        let watch = |kind| signal(kind).ok();
        let (Some(mut interrupt), Some(mut terminate)) =
            (watch(SignalKind::interrupt()), watch(SignalKind::terminate()))
        else {
            return;
        };
        loop {
            tokio::select! {
                _ = interrupt.recv() => self.raise(Signal::Interrupt),
                _ = terminate.recv() => self.raise(Signal::Terminate),
            }
        }
    }
}

/// Replaceable only in code, for tests: no flag or variable loads an adapter.
pub struct Services {
    pub accounts: AccountService,
    pub moves: MoveService,
    pub read_status: ReadStatusService,
    pub submission: SubmissionService,
    pub retrieval: RetrievalService,
}
impl Services {
    pub fn new(repository: AccountConfigRepository) -> Self {
        Self {
            accounts: AccountService::new(repository.clone()),
            moves: MoveService::new(repository.clone()),
            read_status: ReadStatusService::new(repository.clone()),
            submission: SubmissionService::new(repository.clone()),
            retrieval: RetrievalService::new(repository),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Schema,
    AccountList,
    AccountShow,
    AccountTest,
    AccountBindSecret,
    AccountAdd,
    AccountUpdate,
    AccountRename,
    FolderList,
    Search,
    Get,
    Move(MoveAction),
    Mark { read: bool },
    Prepare,
    Send,
    Reply,
    RequestShow,
}

fn program() -> Command<Action> {
    let selected =
        |name, description: &str| Command::new(name, description).required("--account <id>", "explicit account ID");
    let account = Command::new("account", "Provision and inspect accounts")
        .command(Command::new("list", "List sanitized account summaries").action(Action::AccountList))
        .command(selected("show", "Show a sanitized account summary").action(Action::AccountShow))
        .command(selected("test", "Test authentication for the enabled account profiles").action(Action::AccountTest))
        .command(
            selected("bind-secret", "Approve the servers a saved Keychain credential may be sent to")
                .notes("\nShows each server, asks for confirmation, signs in, then records the approval in the Keychain item.\nMust run in a terminal, without --json or --non-interactive. --timeout-ms starts after the confirmation.\n")
                .action(Action::AccountBindSecret),
        )
        .command(
            Command::new("add", "Guide account setup in a terminal, or import an account from JSON")
                .text("--config <path>", "account JSON file, at most 64 KiB; stdin is not supported")
                .flag("--enable-send", "also configure authenticated SMTP during guided setup")
                .flag("--interactive", "request guided setup (requires terminal stdin and stderr)")
                .notes("\nExamples:\n  dispatch account add\n  dispatch account add --config account.json --non-interactive --json\n\nGuided setup: --timeout-ms starts after prompts, when verification begins.\n\nCredentials must be a DISPATCH_* variable or a dispatch.v2 Keychain item. Unattended imports are limited to read-only accounts, and a Keychain item must already be bound to the server. Run other imports in a terminal, without --json or --non-interactive.\n")
                .action(Action::AccountAdd),
        )
        .command(
            selected("update", "Update an existing account’s permissions")
                .flag("--enable-moves", "allow archive and trash for an IMAP account")
                .flag("--disable-moves", "disable archive and trash")
                .flag("--enable-read-status", "allow mark-read and mark-unread for an IMAP account")
                .flag("--disable-read-status", "disable mark-read and mark-unread")
                .text("--config <path>", "capabilities and optional submission profile as JSON")
                .flag("--enable-send", "enable the saved submission profile or reuse a supported retrieval credential")
                .notes("\nChanges that widen access (any --enable flag, or a new submission profile or sender) must run in a terminal, without --json or --non-interactive.\nRevoking access works anywhere.\n")
                .action(Action::AccountUpdate),
        )
        .command(
            selected("rename", "Change an account’s ID")
                .required("--to <id>", "new account ID, not used by another account")
                .notes("\nRequest IDs and sending limits carry over. Message IDs, cursors, and prepared messages made under the old ID stop working: search or prepare again.\nScripts must use the new ID. Must run in a terminal, without --json or --non-interactive.\n\nExample:\n  dispatch account rename --account work --to office\n")
                .action(Action::AccountRename),
        );
    let folder = Command::new("folder", "Discover mailbox folders").command(
        selected("list", "List folders without changing subscription or selection state").action(Action::FolderList),
    );
    let mut message = Command::new("message", "Search metadata and retrieve bounded message bodies")
        .command(
            selected("search", "Search with AND filters and descending UID pagination")
                .text("--folder <path>", "mailbox path (INBOX on the first page; inherited from cursor)")
                .text("--from <text>", "case-insensitive substring of sender address")
                .text("--to <text>", "case-insensitive substring of recipient address")
                .text("--subject <text>", "case-insensitive substring of decoded subject")
                .text("--since <date>", "inclusive receipt time: RFC3339 or YYYY-MM-DD at midnight UTC")
                .text("--before <date>", "exclusive receipt time: RFC3339 or YYYY-MM-DD at midnight UTC")
                .flag("--unread", "only unread messages")
                .text("--cursor <token>", "continue with the original folder and query")
                .integer("--limit <n>", format!("page size (default {}, max {})", limits::PAGE_DEFAULT, limits::PAGE_MAX))
                .optional_integer(
                    "--preview-bytes [n]",
                    format!("enable text previews (default {}, max {})", limits::PREVIEW_DEFAULT, limits::PREVIEW_MAX),
                    limits::PREVIEW_DEFAULT,
                )
                .notes("\nExamples:\n  dispatch message search --account work --unread --preview-bytes --json\n  dispatch message search --account work --cursor <token> --json\n")
                .action(Action::Search),
        )
        .command(
            selected("get", "Fetch metadata and one bounded body from a complete reference")
                .required("--id <reference>", "opaque message reference returned by search")
                .text("--body <mode>", "none, text, or html (default text; text falls back from HTML)")
                .integer("--max-bytes <n>", format!("returned body bytes (default {}, max {})", limits::BODY_DEFAULT, limits::BODY_MAX))
                .notes("\nExample:\n  dispatch message get --account work --id <reference> --body text --max-bytes 16384 --json\n")
                .action(Action::Get),
        );
    for (name, action) in [("archive", MoveAction::Archive), ("trash", MoveAction::Trash)] {
        let command = selected(name, &format!("Move one IMAP message to the account's {name} folder"))
            .required("--id <reference>", "source message reference")
            .required("--request-id <id>", "required unique ID for this move; reuse it only to retry the same move")
            .notes(format!("\nExample:\n  dispatch message {name} --account work --id <reference> --request-id {name}-001 --json\n"));
        message = message.command(command.action(Action::Move(action)));
    }
    for (name, status, read) in [("mark-read", "read", true), ("mark-unread", "unread", false)] {
        let command = selected(name, &format!("Mark one IMAP message {status}"))
            .required("--id <reference>", "opaque message reference returned by search");
        message = message.command(command.action(Action::Mark { read }));
    }
    let outgoing = |name, description: &str| {
        selected(name, description).required("--input <path>", "structured JSON file or - for stdin")
    };
    let message = message
        .command(outgoing("prepare", "Prepare a message for review").action(Action::Prepare))
        .command(
            outgoing("send", "Submit a plain or prepared message")
                .required("--request-id <id>", "account-scoped submission request ID")
                .action(Action::Send),
        )
        .command(
            outgoing("reply", "Prepare or submit a reply to an original message")
                .required("--id <reference>", "original message reference")
                .flag("--prepare-only", "prepare a reply for review")
                .text("--request-id <id>", "account-scoped submission request ID")
                .action(Action::Reply),
        );
    let request = Command::new("request", "Inspect submission outcomes").command(
        selected("show", "Look up a submission request")
            .required("--request-id <id>", "submission request ID")
            .action(Action::RequestShow),
    );
    Command::new("dispatch", "Email retrieval, explicit submission, and account provisioning for agents.")
        .flag("--json", "emit one versioned JSON result")
        .text("--config-dir <path>", "configuration root (overrides DISPATCH_CONFIG_DIR)")
        .integer(
            "--timeout-ms <n>",
            format!(
                "retrieval deadline in milliseconds (default {}, max {}). Submission defaults to {}, max {}",
                limits::TIMEOUT_DEFAULT,
                limits::TIMEOUT_MAX,
                submission_limits::TIMEOUT_DEFAULT,
                submission_limits::TIMEOUT_MAX
            ),
        )
        .flag("--non-interactive", "never prompt")
        .command(
            Command::new("schema", "Show runtime schemas, limits, and command availability").action(Action::Schema),
        )
        .command(account)
        .command(folder)
        .command(message)
        .command(request)
}

/// The given options that exist, under their JSON names.
fn fields(options: &Options, names: &[(&str, &str)]) -> Value {
    let given = names.iter().filter_map(|(flag, name)| Some(((*name).to_owned(), options.get(flag)?.clone())));
    Value::Object(given.collect())
}
fn left(context: &Context) -> u64 {
    context.remaining().as_millis().max(1) as u64
}

struct Invocation<'a> {
    options: Options,
    services: Services,
    interrupts: &'a Interrupts,
    json: bool,
    timeout_ms: u64,
}
impl Invocation<'_> {
    /// Output and prompt flags opt out of prompts explicitly.
    fn attended(&self) -> bool {
        !self.options.has("json") && !self.options.has("non-interactive") && is_terminal()
    }
    fn begin(&self) -> Result<Context> {
        begin(&self.interrupts.cancel, self.timeout_ms, submission_limits::TIMEOUT_MAX as u64)
    }
    fn admin(&self, timeout_ms: u64) -> AdminOptions {
        let (cancel, operator_present) = (self.interrupts.cancel.clone(), self.attended());
        AdminOptions { cancel, timeout_ms: Some(timeout_ms), operator_present, credential: None }
    }
    fn input(&self, names: &[(&str, &str)]) -> Value {
        let mut input = fields(&self.options, names);
        input["timeoutMs"] = self.timeout_ms.into();
        input
    }
    fn account(&self) -> &str {
        self.options.text("account").unwrap_or_default()
    }

    async fn run(&self, action: Action) -> Result<Value> {
        let (options, services, cancel) = (&self.options, &self.services, &self.interrupts.cancel);
        const ACCOUNT: (&str, &str) = ("account", "account");
        const REFERENCE: [(&str, &str); 2] = [ACCOUNT, ("id", "id")];
        Ok(match action {
            Action::Schema => success(discovery()),
            Action::AccountList => success(self.begin()?.run(async { services.accounts.list() }).await?),
            Action::AccountShow => {
                validate(&ACCOUNT_ID, &self.account().into())?;
                success(self.begin()?.run(async { services.accounts.show(self.account()) }).await?)
            }
            Action::AccountTest => {
                validate(&ACCOUNT_TEST_INPUT, &self.input(&[ACCOUNT]))?;
                success(services.accounts.test(self.account(), &self.admin(self.timeout_ms)).await?)
            }
            Action::AccountBindSecret => {
                validate(&ACCOUNT_BIND_INPUT, &self.input(&[ACCOUNT]))?;
                if !self.attended() {
                    return Err(ErrorCode::InteractiveRequired);
                }
                let uses = self.begin()?.run(async { services.accounts.credential_uses(self.account()) }).await?;
                if uses.is_empty() {
                    return Err(ErrorCode::InvalidConfig);
                }
                let options = self.admin(self.timeout_ms);
                setup::confirm_binding(&mut TerminalPrompts::open(self.interrupts)?, self.account(), &uses).await?;
                success(services.accounts.bind_secret(self.account(), &uses, &options).await?)
            }
            Action::AccountAdd => success(self.add_account().await?),
            Action::AccountUpdate => success(self.update_account().await?),
            Action::AccountRename => {
                let input = self.input(&[ACCOUNT, ("to", "newAccount")]);
                let request = validate(&ACCOUNT_RENAME_INPUT, &input)?;
                success(services.accounts.rename(&request, &self.admin(self.timeout_ms)).await?)
            }
            Action::FolderList => services.retrieval.list_folders(&self.input(&[ACCOUNT]), cancel).await,
            Action::Search => {
                let names = [ACCOUNT, ("folder", "folder"), ("cursor", "cursor"), ("limit", "limit")];
                let mut input = self.input(&[&names[..], &[("preview-bytes", "previewBytes")]].concat());
                let filters = ["from", "to", "subject", "since", "before", "unread"].map(|name| (name, name));
                input["query"] = fields(options, &filters);
                services.retrieval.search(&input, cancel).await
            }
            Action::Get => {
                let names = [&REFERENCE[..], &[("body", "body"), ("max-bytes", "maxBytes")]].concat();
                services.retrieval.get(&self.input(&names), cancel).await
            }
            Action::Move(action) => {
                let names = [&REFERENCE[..], &[("request-id", "requestId")]].concat();
                services.moves.move_message(&self.input(&names), action, cancel).await
            }
            Action::Mark { read } => services.read_status.set(&self.input(&REFERENCE), read, cancel).await,
            Action::Prepare | Action::Send | Action::Reply => self.submit(action).await?,
            Action::RequestShow => {
                let input = fields(options, &[ACCOUNT, ("request-id", "requestId")]);
                self.begin()?.run(services.submission.show(&input)).await?
            }
        })
    }

    async fn add_account(&self) -> Result<Value> {
        let (options, accounts) = (&self.options, &self.services.accounts);
        let (config, enable_send) = (options.text("config"), options.has("enable-send"));
        let guided_only = options.has("interactive") && (options.has("non-interactive") || self.json);
        if guided_only || (config.is_some() && (enable_send || options.has("interactive"))) {
            return Err(ErrorCode::InvalidArgument);
        }
        let Some(path) = config else {
            if !self.attended() {
                return Err(ErrorCode::InteractiveRequired);
            }
            let (cancel, timeout_ms, keychain) = (&self.interrupts.cancel, self.timeout_ms, cfg!(target_os = "macos"));
            let setup = Setup { accounts, cancel, timeout_ms, keychain, enable_send };
            return guided_setup(setup, || TerminalPrompts::open(self.interrupts)).await;
        };
        let context = self.begin()?;
        let input = json!({ "config": input::read_account_file(path, &context)?, "timeoutMs": self.timeout_ms });
        let parsed = ACCOUNT_ADD_INPUT.parse(&input).map_err(|_| ErrorCode::InvalidConfig)?;
        accounts.provision(&parsed["config"], &self.admin(left(&context))).await
    }
    async fn update_account(&self) -> Result<Value> {
        let options = &self.options;
        let changes =
            ["enable-moves", "disable-moves", "enable-read-status", "disable-read-status", "enable-send", "config"];
        let mut given = changes.into_iter().filter(|name| options.has(name));
        let (Some(change), None) = (given.next(), given.next()) else { return Err(ErrorCode::InvalidArgument) };
        let context = self.begin()?;
        let mut input = match change {
            "enable-moves" | "disable-moves" => json!({ "allowMoves": change == "enable-moves" }),
            "enable-read-status" | "disable-read-status" => {
                json!({ "allowReadStatus": change == "enable-read-status" })
            }
            "enable-send" => json!({ "enableSend": true }),
            _ => json!({ "config": input::read_account_file(options.text("config").unwrap_or_default(), &context)? }),
        };
        context.check()?;
        input["account"] = self.account().into();
        input["timeoutMs"] = left(&context).into();
        self.services.accounts.update(&input, &self.admin(self.timeout_ms)).await
    }
    async fn submit(&self, action: Action) -> Result<Value> {
        let (options, submission, cancel) = (&self.options, &self.services.submission, &self.interrupts.cancel);
        validate(&ACCOUNT_ID, &self.account().into())?;
        let prepare_only = options.has("prepare-only");
        if action != Action::Prepare && !prepare_only {
            validate(&REQUEST_ID, options.get("request-id").unwrap_or(&Value::Null))?;
        }
        if prepare_only && options.has("request-id") {
            return Err(ErrorCode::InvalidArgument);
        }
        let context = self.begin()?;
        let message = input::read_message(options.text("input").unwrap_or_default(), &context).await?;
        context.check()?;
        let mut input = fields(options, &[("account", "account"), ("request-id", "requestId"), ("id", "id")]);
        input["message"] = message;
        input["timeoutMs"] = left(&context).into();
        match action {
            Action::Prepare => submission.prepare(&input, cancel).await,
            Action::Send => submission.send(&input, cancel).await,
            _ => {
                input["prepareOnly"] = prepare_only.into();
                submission.reply(&input, cancel).await
            }
        }
    }
}

/// The width of the terminal that help is shown on.
fn columns() -> usize {
    // SAFETY: the kernel fills the structure, which stays valid for the call.
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        let known = libc::isatty(1) == 1 && libc::ioctl(1, libc::TIOCGWINSZ, &mut size) == 0;
        if known {
            size.ws_col.into()
        } else {
            80
        }
    }
}

pub struct Outcome {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}
pub async fn run(mut args: Vec<String>, factory: impl FnOnce(AccountConfigRepository) -> Services) -> Outcome {
    let interrupts = Interrupts::default();
    let listener = tokio::spawn(interrupts.clone().listen());
    let json = args.iter().any(|arg| arg == "--json");
    if args.is_empty() || (args.len() == 1 && json) {
        args.push("--help".into());
    }
    let mut shown = None;
    let command = async {
        let program = program();
        let (action, options) = match args::parse(&program, args, columns())? {
            Parsed::Help(help) => return Ok(success(json!({ "help": help }))),
            Parsed::Run(action, options) => (*action, options),
        };
        shown = Some(action);
        if action == Action::Schema {
            return Ok(success(discovery()));
        }
        let submits = matches!(action, Action::Prepare | Action::Send | Action::Reply);
        let schema = if submits { &SUBMISSION_TIMEOUT_MS } else { &TIMEOUT_MS };
        let timeout = match options.get("timeout-ms") {
            Some(timeout) => validate(schema, timeout)?.as_u64(),
            None if submits => Some(submission_limits::TIMEOUT_DEFAULT as u64),
            None => Some(limits::TIMEOUT_DEFAULT as u64),
        };
        let timeout_ms = timeout.ok_or(ErrorCode::InvalidArgument)?;
        begin(&interrupts.cancel, timeout_ms, submission_limits::TIMEOUT_MAX as u64)?.check()?;
        let environment = std::env::var_os("DISPATCH_CONFIG_DIR");
        let home = std::env::home_dir().unwrap_or_default();
        let current = std::env::current_dir().unwrap_or_else(|_| Path::new("/").into());
        let root = resolve_config_root(options.text("config-dir"), environment, &home, &current)?;
        let services = factory(AccountConfigRepository::new(&root)?);
        Invocation { options, services, interrupts: &interrupts, json, timeout_ms }.run(action).await
    };
    let result = command.await.unwrap_or_else(failure);
    listener.abort();
    let text = if json { format!("{result}\n") } else { render::render(shown, &result) };
    let Some(code) = result["error"]["code"].as_str() else {
        return Outcome { status: 0, stdout: text, stderr: String::new() };
    };
    let status = exit_code(ErrorCode::parse(code).unwrap_or(ErrorCode::InternalError), interrupts.first.get().copied());
    let (stdout, stderr) = if json { (text, String::new()) } else { (String::new(), text) };
    Outcome { status, stdout, stderr }
}

/// Runs the arguments of this process, prints the result, and exits.
pub fn main(factory: impl FnOnce(AccountConfigRepository) -> Services) -> ! {
    let args = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime starts");
    let outcome = runtime.block_on(run(args, factory));
    // A reader that has gone away is not an error of the command.
    let _ = std::io::stdout().write_all(outcome.stdout.as_bytes()).and_then(|()| std::io::stdout().flush());
    let _ = std::io::stderr().write_all(outcome.stderr.as_bytes());
    // Name lookups and input reads in progress would delay a normal return.
    std::process::exit(outcome.status)
}
