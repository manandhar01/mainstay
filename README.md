# mainstay

Shared parts for self-hosted apps on axum 0.8 and Postgres (sqlx 0.9): one tested copy of the code
each app would otherwise carry itself. It isn't a framework: an app keeps its own `main`, router,
state and tables, and calls what it needs.

## Use

```toml
[dependencies]
mainstay = { git = "https://github.com/manandhar01/mainstay", tag = "v0.2.8", features = ["db", "password", "server"] }

[dev-dependencies]
mainstay-test = { git = "https://github.com/manandhar01/mainstay", tag = "v0.2.8" }
```

Pin a tag. `0.x.0` may need changes in the app, listed in [CHANGELOG.md](CHANGELOG.md); `0.x.y` never
does. [`mainstay/examples/app.rs`](mainstay/examples/app.rs) shows how the parts fit together.

| Feature | Modules |
|---|---|
| always | `config`, `limit`, `patch`, `secret`, `token` |
| `password` | `password` (Argon2id) |
| `bcrypt` | reading old bcrypt hashes; turns on `password` |
| `http` | `client_ip`, `cookie`, `csrf`, `error`, `json`, `list`, `web` |
| `validate` | `json::ValidJson`, with `validator` rules; turns on `http` |
| `db` | `health`, and database errors in `error` and `cause`; turns on `http` |
| `server` | `serve`, `workers` |
| `http` or `server` | `cause`: why something failed, in words safe for a log |
| `mail` | `mail`: sending through a mail server and a backup, their settings, and why it failed in words safe for a log |
| `outbox` | `outbox`: emails that wait to be sent, in a table of its own; turns on `db` and `server` |
| `report` | `report`: errors and panics sent to a server that speaks Sentry's protocol, without private data |
| `save-once` | `save_once`: a save that is sent twice is recorded once, in a table of its own; turns on `db` |
| `codes` | `codes`: one-time codes sent by email, in a table of its own; turns on `db` |
| `google` | `google`: who signed in, from the token that Google signs |
| `openapi` | `utoipa` schemas; turns on `http` |
| `bs` | `bs`: dates of the Nepali calendar, Bikram Sambat, to AD and back, and Nepal's fiscal year |

An app that sets profiles for its own build should keep `argon2` and `blake2` optimised in `dev`, or
each password check takes about a second in tests:

```toml
[profile.dev.package.argon2]
opt-level = 3

[profile.dev.package.blake2]
opt-level = 3
```

`mainstay-test` gives each test its own migrated database on the server in `DATABASE_URL`, and a client
for sending requests to a router. It drops only databases named `<app>_t_…` and `<app>_tpl_…`. Its
feature `mail` adds a stand-in for a mail server, `report` shows what an error report would hold, and
`google` makes tokens as Google signs them.

[`docs/shared-features.md`](docs/shared-features.md) says how to lay out common tables, and a feature that
may move here later.

## Work on it

`scripts/check.sh` runs everything CI does. It needs a Postgres whose user may create databases: the
one in `DATABASE_URL`, or `localhost:5432`.
