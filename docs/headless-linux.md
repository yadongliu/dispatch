# Headless Linux

How to run Dispatch on servers and in containers, where there is no desktop keyring.

## Credentials

A Keychain reference in `config.json` needs no change to work on Linux:

```json
{ "kind": "keychain", "service": "dispatch.v2", "account": "work" }
```

Dispatch reads it from a file named `dispatch.v2.work` in `$CREDENTIALS_DIRECTORY`, which systemd sets, or
in `/run/secrets` when that is unset. The account may contain only letters, digits, `.`, `_`, and `-`.

The first line of the file is a marker and the servers that may receive the secret. The rest is the secret,
without one final newline:

```text
dispatch.binding.v1 imap:imap.example.com:993 smtp:smtp.example.com:587
the-app-password
```

Protocol, host, and port must match the account. A Gmail grant uses `gmail:oauth2.googleapis.com:443`.
A missing file, a missing marker, or another server gives `AUTH_REQUIRED` before any connection opens.

Dispatch never writes these files. To approve a server, edit the first line: `account bind-secret` only
checks it. Guided `account add` offers environment variables only, so add these accounts with
`account add --config`.

`DISPATCH_*` environment variables also work, but they carry no server list: a caller that can write a
configuration can send them to any server.

| Runtime | Setup |
| --- | --- |
| systemd | `LoadCredential=dispatch.v2.work:/etc/dispatch/work`, or `LoadCredentialEncrypted=` for a file encrypted at rest |
| Docker Compose, Podman | A secret whose name or target is `dispatch.v2.work` |
| Kubernetes | A Secret with the key `dispatch.v2.work`, mounted as a volume. Set `CREDENTIALS_DIRECTORY` to the mount path |

Make files readable only by the user that runs Dispatch. Any other program running as that user can read
them, including an agent with a shell.

## State

Keep the configuration directory on a persistent volume. It holds the request records that prevent a
message from being sent twice and that sending limits are counted from. The file system must support hard links.

Do not use one configuration directory from two containers or hosts at once. Each sees only its own
processes, so a request still running in the other one is reported as `unknown`. It is not sent again.

## Certificates

Only the built-in public roots are trusted, not those of the system. For a private CA, set
`NODE_EXTRA_CA_CERTS` to a PEM file, such as `/etc/ssl/certs/ca-certificates.crt`.
