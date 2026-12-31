# Repository Guidelines

Dispatch is a Rust port of the TypeScript email CLI.
Preserve compatibility with the TypeScript CLI’s JSON output, exit codes, help text, configuration,
and request records. Check `docs/port.md` for known differences.

## Build and Development

The full test suite needs Node.js 22 or newer, Python 3, and OpenSSL.

- `tools/test.sh` checks formatting, runs Clippy and Rust tests, builds binaries and examples,
  then runs Node’s CLI tests.
- `tools/test-keychain.sh` tests the Keychain helper on macOS using a temporary keychain.
- `js-tests` run the binaries in `target/debug`. Before running them alone, run `cargo build --bins --examples`.

## Testing

Add Rust integration tests in `tests/<feature>.rs` with descriptive `#[test]` function names.
Reuse `tests/support/` for shared helpers. Run `cargo test --test contracts` to check published
schemas against fixtures in `tests/golden/`. Cover user-visible CLI changes in
`js-tests/*.test.mjs` using `node:test`. Use loopback servers and synthetic credentials.
Never connect tests to a real mailbox.

## Commits and Pull Requests

Follow the history’s imperative, sentence-case subjects, such as “Add Gmail retrieval and an address
parser that follows nodemailer”. In pull requests, summarize the behavior change, link related issues
when applicable, and list checks run. Include sample command output for CLI changes and explain any
intentional differences from the TypeScript version.
