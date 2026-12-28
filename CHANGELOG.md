# Changelog

## 0.1.3 (2026-12-28)

- `mail::Error` tells its two parts: `main()` and `backup()` are each server's `Failed`, if it was
  asked. So an app can ask how far each came, such as to tell a refused email from a failed sign-in.

## 0.1.2 (2026-12-28)

Nothing changes for an app that doesn't turn on `mail`. One that does also needs `lettre` 0.11.26 or
later among its own dependencies, to make its emails.

- New feature `mail`. `mail::Server` sends an email that the app made and checks that signing in works.
  A server that took the email and never answers the goodbye has still taken it. An error shows the
  numbers of the server's answer and what common ones mean, never what the server said: that can quote
  the receiver, and is in `Failed::own_words`.
- `mail::Mailer` adds a second mail server for what the first doesn't take. A time limit around its `send`
  has to be longer than `Limits::longest_send`.
- `mail::check` says in one line for the log whether email works, with a prefix of the app's choice.
- `mainstay-test`: new feature `mail`, with a stand-in for a mail server that can refuse, stall or go away.

## 0.1.1 (2026-12-25)

- `json::Json` and `ValidJson` no longer build the whole body in memory first. A crafted body could
  take over 80 times its own size; now it takes its own size, plus what its type keeps. (A type with
  serde's `flatten` or `untagged` still collects more than it keeps.)
- A field sent twice is refused with a 422. Before, the last one counted.

## 0.1.0 (2026-12-25)

First release: passwords, tokens, cookies, attempt limits, the caller's address, errors, JSON bodies,
lists, settings, health, serving, workers, the web app and its security headers, and test databases.
