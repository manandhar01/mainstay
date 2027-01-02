#!/usr/bin/env bash
# Everything that must pass before a merge; CI runs the same.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
# What changes when bcrypt is off.
cargo test --quiet -p mainstay --lib --features password password::
# Each feature alone, so a dependency missing from one shows.
cargo clippy -p mainstay --no-default-features -- -D warnings
for f in password bcrypt http validate db server mail outbox save-once codes google report openapi bs; do
    echo "feature $f"
    cargo clippy --quiet -p mainstay --no-default-features --features "$f" -- -D warnings
done
echo "all checks passed"
