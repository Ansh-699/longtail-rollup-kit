#!/usr/bin/env bash
# Rebuilds the two mock programs of rollup-kit-test and refreshes the
# committed binaries the harness embeds (crates/rollup-kit-test/fixtures).
# Run it after changing anything under crates/rollup-kit-test/mocks.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.local/share/solana/install/active_release/bin:$PATH"

for mock in magic dlp; do
  cargo build-sbf --manifest-path "crates/rollup-kit-test/mocks/$mock/Cargo.toml" --sbf-out-dir target/deploy
  cp "target/deploy/mock_$mock.so" crates/rollup-kit-test/fixtures/
done
sha256sum crates/rollup-kit-test/fixtures/*.so
