#!/usr/bin/env bash
# Runs a command against a local Solana validator plus a local MagicBlock
# rollup, then stops both and deletes their ledgers. Nothing leaves the
# machine.
#
#   scripts/local-rollup.sh <program id>=<program.so> [...] -- <command> [args]
#
#   scripts/local-rollup.sh "$ID=target/deploy/counter.so" -- \
#     node scripts/spike-counter.mjs --program "$ID" --l1 localnet --er er-local --send
#
# Needs `mb-test-validator` and `ephemeral-validator` on PATH
# (`npm i -g @magicblock-labs/ephemeral-validator`; written against 2.0.3).
# The base validator already carries MagicBlock's delegation, permission,
# VRF, Hydra and ephemeral SPL programs. The rollup's identity is
# mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev.
#
# The rollup preallocates about 8 GB under LOCAL_ROLLUP_DIR (default
# ./.local-rollup). Keep that on a real disk: on a tmpfs /tmp it eats RAM
# and can hit a quota.
set -euo pipefail

dir=${LOCAL_ROLLUP_DIR:-$PWD/.local-rollup}
programs=()
while [ $# -gt 0 ] && [ "$1" != "--" ]; do
  programs+=(--bpf-program "${1%%=*}" "$(realpath "${1#*=}")")
  shift
done
[ "${1:-}" = "--" ] && shift
if [ $# -eq 0 ]; then
  echo "usage: $0 <program id>=<program.so> [...] -- <command> [args]" >&2
  exit 2
fi

mkdir -p "$dir"
free_kb=$(df --output=avail -k "$dir" | tail -1)
if [ "$free_kb" -lt $((10 * 1024 * 1024)) ]; then
  echo "local-rollup: needs 10 GB free under $dir, found $((free_kb / 1024 / 1024)) GB" >&2
  exit 1
fi

cat >"$dir/er.toml" <<EOF
remotes = ["http://127.0.0.1:8899", "ws://127.0.0.1:8900"]

[aperture]
listen = "127.0.0.1:7799"

[ledger]
reset = true

[engine.accountsdb]
directory = "$dir/er/accountsdb"

[engine.ledger]
directory = "$dir/er/ledger"
EOF

pids=()
cleanup() {
  # Each validator leads its own process group (setsid), wrapper and child.
  for pid in "${pids[@]}"; do kill -TERM -- "-$pid" 2>/dev/null || true; done
  for _ in $(seq 20); do
    alive=0
    for pid in "${pids[@]}"; do kill -0 -- "-$pid" 2>/dev/null && alive=1; done
    [ "$alive" = 0 ] && break
    sleep 0.5
  done
  for pid in "${pids[@]}"; do kill -KILL -- "-$pid" 2>/dev/null || true; done
  rm -rf "$dir/l1" "$dir/er"
}
trap cleanup EXIT

healthy() {
  curl -s -m 2 "$1" -X POST -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"getHealth"}' | grep -q '"ok"'
}
wait_for() {
  for _ in $(seq 90); do
    healthy "$1" && return 0
    sleep 1
  done
  echo "local-rollup: $2 did not come up; see $dir/$2.log" >&2
  exit 1
}

cd "$dir"
setsid mb-test-validator --reset --ledger "$dir/l1" "${programs[@]}" >"$dir/l1.log" 2>&1 &
pids+=($!)
wait_for http://127.0.0.1:8899 l1
# Programs loaded at genesis are not executable in the first slots, and the
# rollup's own set-up transaction is refused (UnsupportedProgramId) if it
# arrives before they are.
for _ in $(seq 30); do
  slot=$(curl -s -m 2 http://127.0.0.1:8899 -X POST -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"getSlot"}' | sed -E 's/.*"result":([0-9]+).*/\1/')
  [ "${slot:-0}" -ge 8 ] 2>/dev/null && break
  sleep 0.5
done
RUST_LOG=${RUST_LOG:-info} setsid ephemeral-validator "$dir/er.toml" >"$dir/er.log" 2>&1 &
pids+=($!)
wait_for http://127.0.0.1:7799 er
cd "$OLDPWD"

"$@"
