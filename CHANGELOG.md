# Changelog

## 0.2.9 (2027-01-02)

Nothing an app must do.

- New feature `bs`: dates of the Nepali calendar, Bikram Sambat, to AD and back, for BS 1970 to 2090, and
  Nepal's fiscal year. Dates from BS 2084 on are provisional until its official calendar is out. An app with
  a table of its own in the database keeps that, and a test that it is the same as `bs::days_in_month`.
- `mainstay-test`: where Postgres can clone files (18 or newer, on a disk that can), each test's database is a
  clone of the template. That writes far less to disk, and a suite with many tests is a little faster.
  Elsewhere it is copied as before.

## 0.2.8 (2026-12-30)

Nothing an app must do.

- Fixed: `Outbox::retry_failed` passed over an email whose try was cut off, as by a restart, so after several
  failures it could wait up to 12 hours although the mail server was back. Such a try now counts as failed
  once the shortest gap has passed since it began, with `the try never ended` in `last_error`.

## 0.2.7 (2026-12-30)

Nothing an app must do.

- `mail::MailConfig`: reads the settings of the mail server and of its backup, by the same names in every app
  (`SMTP_…`, `MAIL_FROM` and `SMTP_BACKUP_…`), and makes the `Mailer`. An app that wants it keeps one in its
  settings in place of twelve fields of its own, and drops its own code that turns those into a `Mailer`.
  `MailConfig::NAMES` lists the settings, for a test that the app's container gets them all.

## 0.2.6 (2026-12-29)

Nothing an app must do.

- New feature `codes`: one-time codes that an app sends by email, for a forgotten password or to confirm an
  address, also for somebody without an account yet. Six digits, 15 minutes, five tries. They are in a table
  of its own, `sys_email_codes`. An app that wants it copies `codes::SQL` into a migration, sends the code
  that `codes::make` gives, and calls `codes::purge` now and then.
- New feature `google`: checks the token that Google gives a web page after somebody signed in, and says who
  it was. It also says whether Google runs the address itself. Any other address may have passed to somebody
  else since Google checked it. Finding or making the account, and signing in, stay with the app.
- `mainstay-test`: new feature `google` makes such tokens for an app's tests.
- `docs/shared-features.md`: how people sign in, the same in every app.

## 0.2.5 (2026-12-29)

Nothing an app must do.

- `save_once::Key::hash`: the hash of the key, for what must work again with the same key but isn't a saved
  record.
- `outbox::forget_older`: as `forget`, but only emails queued longer ago than a given time, for an address
  that an account had earlier.

## 0.2.4 (2026-12-29)

Nothing an app must do.

- `mainstay-test`: `table::assert_same` looks for the table in the schema that the connection uses, not only
  in `public`, so it also works in an app whose tests have a schema each.
- `docs/shared-features.md`: which columns of `sys_sessions` are only for apps that record them, what the
  table of refresh tokens holds, and when a time may have no zone.

## 0.2.3 (2026-12-29)

Nothing an app must do, and nothing changes for one that turns on neither `outbox` nor `save-once`.

- `health`: the docs name one address for all apps, `GET /api/health`, and say what to ask when a web app
  stands in front. The check itself is as before.
- `docs/shared-features.md`: how apps lay out common tables, and features that may move here later. A
  feature of this crate may now have tables of its own.
- `mainstay-test`: `table::assert_same` checks that an app's table is the one that a feature of this crate
  works with.
- New feature `outbox`: emails wait in a table of its own, `sys_email_outbox`, until they are sent. An app
  that wants it copies `outbox::SQL` into a migration, queues emails in its transactions, and starts the
  worker with its own way to send one. The content is wiped once an email is sent or given up.
  `Outbox::retry_failed` is for when the mail server is back.
- New feature `save-once`: a save that is sent again with the same `Idempotency-Key` is recorded once, and
  gets the first answer. The key goes into a table of its own, `sys_saved_requests`, in the transaction that
  saves. An app that wants it copies `save_once::SQL` into a migration and calls `save_once::purge` now and
  then.

## 0.2.2 (2026-12-28)

Nothing an app must do, and nothing changes for one that doesn't turn on `report`.

- New feature `report`. `report::start` sends errors and panics to a server that speaks Sentry's
  protocol, and `report::layer` joins it to the app's log. The user, the request's content, email
  addresses and private fields never leave; an app adds its own field names to the common ones. Dropping
  the guard takes at most 2 seconds, also when the server never answers.
- `report::dsn` only checks a DSN. Its error doesn't show it, and `cause::of` tells it.
- `mainstay-test`: new feature `report`. `report::sent` gives back what would have been sent, so that an app
  can test its own private fields.

An app that has its own copy can drop its scrubbing, its guard with a thread, its `tracing` layers, and
`sentry` and `rustls` from its dependencies if nothing else needs them: it uses `mainstay::report::sentry`,
since with two versions reports are lost without a word. For the same error or panic the message, logger,
exception, tags and extra are as in Sentry's own crate, so the server groups them as before. Look for these
differences:

- The common names may be more than the app had, such as `session` or `otp`. Pass those of its own that are
  missing. One of up to three letters matches only as a word of its own.
- No `SENTRY_…` variable is read, nor `SSL_VERIFY`. Without an environment an event has none, where Sentry's
  crate says "production" or "development".
- tower-http's line about a caught panic is left out like its "response failed", so a handler that panics
  is reported once and not twice.

## 0.2.1 (2026-12-28)

Nothing an app must do.

- `cause` says "the host's name can't be looked up" for a database, or another server, whose name isn't
  found. Before, the log said only "uncategorized error".
- `cause::of` tells a failed migration by its number, with the database error's code. Before, it left out
  the number, and all of an error such as a missing migration. An app that added the number itself, as
  `Safe`, can drop that; until then the log may say it twice.
- The docs say when `client_ip::resolve` gives the proxy's own address, and that `Server::drain` can't cut
  off a handler that never awaits.

## 0.2.0 (2026-12-28)

An answer changes, and so does what the log says.

**No private data in the log**

- `Error` and `Workers` no longer log an error's own text, which can quote a value. New module `cause`
  tells an error by what can't hold one: the app's own fixed context, then Postgres's SQLSTATE code with
  the names of the table, column and constraint, or the kind of error. `Error` prints the same with `{}`
  and `{:?}`.
- A text built at run time, `format!("…")` or `anyhow!("… {x}")`, is left out, and the log says so.
  `cause::Safe` marks one that may be logged, as a context or as the error itself.

**A database that can't be reached is a 503**, with the code `DATABASE_UNAVAILABLE`, instead of a 500.
`cause::database_unreachable` says what counts. Any other failed query is still a 500. Both are logged as
errors, the 503 as "the database can't be reached".

**New handlers** `error::no_such_address` (404) and `error::wrong_method` (405, with `Allow`) give the usual
JSON body. Nothing changes for an app that doesn't add them.

`Error` is now `#[non_exhaustive]`. No other answer changes, and neither do the `openapi` schemas.

What an app must do:

- Log errors with `cause::of` or `cause::of_database` in its own lines too, instead of `%e`, `{e:#}` or
  `{e:?}`: updating changes only what this crate logs. Keep texts that can't hold private data, such as
  those about public data it downloads: mark them `Safe`, or go on logging them as they are.
- Look for errors made with `format!` or `anyhow!("… {x}")` that reach `Error::Internal` or a worker. Give
  them a fixed `.context("…")`, or mark them `Safe` if no part comes from a person.
- If it recognises a save sent again, not treat a 503 as "not saved": the connection can be lost after
  Postgres saved. Check too that a save cut off by a lost database can be sent again afterwards.
- Check what its clients do with a 503, and anything that searches the log for the old texts.
- Add a last arm, `_ =>`, where it matches every variant of `Error`.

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
