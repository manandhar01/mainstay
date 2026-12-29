# mainstay

Shared parts for self-hosted axum and Postgres apps. How the parts fit together:
`mainstay/examples/app.rs`.

## Rules

1. A part goes in only when two apps need it.
2. It never sees an app's state, tables or settings struct. It takes plain values or a pool. A feature
   may have tables of its own: `docs/shared-features.md`.
3. Nothing runs a migration, starts a worker or sets up logging by itself. The app calls it.
4. A bug fixed here gets a test here, seen failing first.
5. Nothing private goes in: no host names, addresses, or details of how an app is set up. This
   repo is public: that covers commit messages and PR texts too, and weaknesses of an app that uses
   it. Designs that name an app belong in that app's repo.
6. Error messages never contain a value that a person or a settings file supplied.

No feature is on by default, and a module needs only the features it is listed under in `README.md`.

## Commands

`scripts/check.sh` before every merge. It needs Postgres: `DATABASE_URL`, or `localhost:5432`.

## Workflow

- Branch off master, one PR per change, targeting master.
- A change goes under "Unreleased" in `CHANGELOG.md`, with what an app must do.
- A release: set the version in `Cargo.toml` and the changelog, merge, then tag `vX.Y.Z` on master.
  `0.x.0` may break an app; `0.x.y` never does. Never move a tag.
- GitHub only, not crates.io.
