# The port from TypeScript

Ported from the Dispatch workspace at commit 1581f7f: `packages/core` and `packages/cli`. The retired
TUI is not part of it.

## Tests

| Original tests | Here |
| --- | --- |
| `cli`, `commands`, `setup` (`packages/cli/test`) | Run as JavaScript in `js-tests`, changed only to start the Rust binary |
| `scripts/package-retrieval.mjs` | Runs as JavaScript in `js-tests/package.test.mjs` |
| `gmail.test.mjs`, two in-process setup tests | `tests/cli.rs` |
| Vitest suites of `packages/core` | `tests/*.rs`; each file names its origin |

The Vitest suites import and mock TypeScript classes, so they cannot run against a Rust program.
These cases have no direct counterpart:

- "local commands start without loading mail protocol libraries", and cancelling while the parser module
  loads: they concern Node module loading.
- Rejecting concurrent use of one gateway, and cancelling through `close`: a gateway holds no connection
  between requests, so concurrent requests are independent. Dropping a request closes its connection.
- Redaction of unexpected exceptions: errors are codes from a fixed list and carry no text.
- The npm packaging checks of `test-package.mjs`.

`examples/fixture.rs` is the CLI with fake providers that the JavaScript tests start. The production
binary has no such hook.

## Comparisons

`tools/parity` gives random input to both versions:

- `cli.mjs`: output, errors, help, and exit codes of the two programs.
- `state.mjs`: both programs take turns on one configuration directory, including prepared messages,
  request and move records, renames, and references.
- The others compare parsers with the Node libraries: dates, header words, charsets, addresses, HTML
  conversion, IMAP paths and responses, and composed messages as `mailparser` reads them.

## Known differences

- **IMAP commands.** No `LIST` before opening a mailbox, no `NAMESPACE`, and no `LOGOUT`. The connection
  is closed instead. `ID NIL` is sent once after login where the server supports it.
- **Malformed input.** Some malformed IMAP lines are accepted that imapflow rejects. The number of
  replacement characters for broken East Asian header bytes can differ. JSON strings with half of a
  surrogate pair, and JSON nested deeper than 128 levels, are rejected.
- **Sent messages** have the same headers and content as nodemailer's, but boundaries, line folding, and
  the split of encoded subjects can differ in bytes.
- **Node settings.** `NODE_EXTRA_CA_CERTS` works. `NODE_TLS_REJECT_UNAUTHORIZED=0` stops Gmail commands as
  before and never turns verification off. Other Node options have no effect.
- **Linux credentials.** Keychain references are read from mounted secret files, and the `AUTH_REQUIRED` help
  says so. The TypeScript version refuses them on Linux. See [Headless Linux](headless-linux.md).
- **Process start times** come from `/proc` on Linux instead of `ps`, which container images often lack.
- **Keychain.** The helper is `dispatch-keychain` beside the executable, built only on request. See the README.

## Not verified

No live mailbox, SMTP server, or Gmail account was used. The Keychain helper has the same source as the
original and compiles, but its integration test was not run for the port.
