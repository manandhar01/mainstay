# Changelog

## 0.1.1 (2026-12-25)

- `json::Json` and `ValidJson` no longer build the whole body in memory first. A crafted body could
  take over 80 times its own size; now it takes its own size, plus what its type keeps. (A type with
  serde's `flatten` or `untagged` still collects more than it keeps.)
- A field sent twice is refused with a 422. Before, the last one counted.

## 0.1.0 (2026-12-25)

First release: passwords, tokens, cookies, attempt limits, the caller's address, errors, JSON bodies,
lists, settings, health, serving, workers, the web app and its security headers, and test databases.
