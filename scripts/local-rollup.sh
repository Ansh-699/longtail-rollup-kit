#!/usr/bin/env bash
# Runs a command against a local Solana validator plus a local MagicBlock
# rollup, then stops both and deletes their ledgers. Nothing leaves the
# machine.
#
#   scripts/local-rollup.sh <program id>=<program.so>[@<upgrade authority>] [...] -- <command> [args]
#
#   scripts/local-rollup.sh "$ID=target/e2e/counter.so@target/e2e/authority.json" -- \
#     node scripts/spike-counter.mjs --program "$ID" --authority target/e2e/authority.json --send
#
# A program is loaded with upgrades disabled, or with `@<upgrade authority>`
# (a pubkey or a keypair file) as an upgradeable program whose ProgramData
# names that key as its upgrade authority: an init that requires the upgrade
# authority (rollup_kit::account::require_upgrade_authority) needs it.
#
# Needs `mb-test-validator` and `ephemeral-validator` on PATH
# (`npm i -g @magicblock-labs/ephemeral-validator`; written against 2.0.3).
# The base validator already carries MagicBlock's delegation, permission,
# VRF, Hydra and ephemeral SPL programs. The rollup's identity is
# mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev.
#
# LOCAL_ROLLUP_PRIVATE=1 also starts the query filtering service on
# 127.0.0.1:6699, the token-gated front door a private rollup is read through.
# LOCAL_ROLLUP_CRANKER=1 starts Hydra's crank runner against the rollup, so
# scheduled cranks fire on their own; its throwaway key is funded here and
# delegates itself. LOCAL_ROLLUP_VRF starts MagicBlock's randomness oracle:
# "base" (or 1) watches the local Solana validator, for requests sent there
# on the default queue Cuj97gg...; "er" watches the rollup; "both" runs one of
# each. Its default identity is the oracle the preloaded queues name.
#
# The rollup preallocates 8.1 GB under LOCAL_ROLLUP_DIR (default
# ./.local-rollup): two 4 GiB files, executions.db and blockstore.db, in its
# first ledger superblock, whatever the superblock length (measured 10 Dec
# 2026; AccountsDB itself takes a few MB). Keep that on a real disk: on a
# tmpfs /tmp it eats RAM and can hit a quota. LOCAL_ROLLUP_MIN_FREE_GB
# (default 8.6) is the free space required before starting.
#
# One run at a time on this machine: the ports are fixed. A second caller
# waits for the first to finish, up to LOCAL_ROLLUP_WAIT seconds (default
# 7200), on a lock file outside every repository (LOCAL_ROLLUP_LOCK, default
# ~/.cache/rollup-kit/local-rollup.lock), and says whose run it waits for.
# A caller that gives up exits with 75 and touches nothing.
set -euo pipefail

dir=${LOCAL_ROLLUP_DIR:-$PWD/.local-rollup}
invocation="$*"
programs=()
while [ $# -gt 0 ] && [ "$1" != "--" ]; do
  id=${1%%=*}
  spec=${1#*=}
  so=${spec%@*}
  if [ "$so" = "$spec" ]; then
    programs+=(--bpf-program "$id" "$(realpath "$so")")
  else
    authority=${spec##*@}
    [ -f "$authority" ] && authority=$(realpath "$authority")
    programs+=(--upgradeable-program "$id" "$(realpath "$so")" "$authority")
  fi
  shift
done
[ "${1:-}" = "--" ] && shift
if [ $# -eq 0 ]; then
  echo "usage: $0 <program id>=<program.so>[@<upgrade authority>] [...] -- <command> [args]" >&2
  exit 2
fi

lock=${LOCAL_ROLLUP_LOCK:-$HOME/.cache/rollup-kit/local-rollup.lock}
mkdir -p "$(dirname "$lock")"
# The validators inherit the lock, so validators that outlive a killed
# launcher still hold it: nobody starts against ports they occupy.
exec 9<>"$lock"
if ! flock -n 9; then
  wait_s=${LOCAL_ROLLUP_WAIT:-7200}
  echo "local-rollup: waiting up to $wait_s s for the run that holds $lock ($(cat "$lock.who" 2>/dev/null || echo "holder unknown"))" >&2
  waited=$SECONDS
  if ! flock -w "$wait_s" 9; then
    echo "local-rollup: gave up after $wait_s s; that run still holds $lock" >&2
    exit 75
  fi
  echo "local-rollup: got the lock after $((SECONDS - waited)) s" >&2
fi
echo "pid $$ in $PWD since $(date '+%F %T'): $invocation" >"$lock.who"

mkdir -p "$dir"
free_kb=$(df --output=avail -k "$dir" | tail -1)
need_kb=$(awk -v gb="${LOCAL_ROLLUP_MIN_FREE_GB:-8.6}" 'BEGIN { printf "%d", gb * 1024 * 1024 }')
if [ "$free_kb" -lt "$need_kb" ]; then
  echo "local-rollup: needs ${LOCAL_ROLLUP_MIN_FREE_GB:-8.6} GB free under $dir (the rollup preallocates 8.1 GB), found $(awk -v kb="$free_kb" 'BEGIN { printf "%.1f", kb / 1048576 }') GB" >&2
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
  rm -rf "$dir/l1" "$dir/er" "$dir/cranker.json"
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
if [ -n "${LOCAL_ROLLUP_PRIVATE:-}" ]; then
  # The front door of a private rollup: reads pass only with a token whose
  # wallet the account's permission lists. Public on 6699, rollup behind it.
  setsid query-filtering-service --listen-addr 127.0.0.1:6699 --listen-addr-ws 127.0.0.1:6700 \
    --ephemeral-url http://127.0.0.1:7799 --ephemeral-url-ws ws://127.0.0.1:7800 >"$dir/qfs.log" 2>&1 &
  pids+=($!)
  for _ in $(seq 30); do
    curl -s -m 2 -o /dev/null "http://127.0.0.1:6699/auth/challenge?pubkey=11111111111111111111111111111111" && break
    sleep 0.5
  done
fi
case "${LOCAL_ROLLUP_VRF:-}" in
  "") ;;
  1 | base | er | both)
    if [ "$LOCAL_ROLLUP_VRF" != er ]; then
      setsid vrf-oracle --rpc-url http://127.0.0.1:8899 --websocket-url ws://127.0.0.1:8900 >"$dir/vrf-base.log" 2>&1 &
      pids+=($!)
    fi
    if [ "$LOCAL_ROLLUP_VRF" = er ] || [ "$LOCAL_ROLLUP_VRF" = both ]; then
      setsid vrf-oracle --rpc-url http://127.0.0.1:7799 --websocket-url ws://127.0.0.1:7800 >"$dir/vrf-er.log" 2>&1 &
      pids+=($!)
    fi
    ;;
  *)
    echo "local-rollup: LOCAL_ROLLUP_VRF must be base, er or both" >&2
    exit 2
    ;;
esac
if [ -n "${LOCAL_ROLLUP_CRANKER:-}" ]; then
  solana-keygen new --no-bip39-passphrase --silent --force -o "$dir/cranker.json" >/dev/null
  solana airdrop 10 "$(solana-keygen pubkey "$dir/cranker.json")" --url http://127.0.0.1:8899 >/dev/null
  setsid hydra-cranker --ephemeral --rpc-url http://127.0.0.1:7799 --ws-url ws://127.0.0.1:7800 \
    --base-rpc-url http://127.0.0.1:8899 --keypair "$dir/cranker.json" --prometheus-port 9797 >"$dir/cranker.log" 2>&1 &
  pids+=($!)
  for _ in $(seq 60); do
    curl -s -m 2 -o /dev/null http://127.0.0.1:9797/metrics && break
    sleep 0.5
  done
fi
cd "$OLDPWD"

# The command does not hold the lock; this script does until it has cleaned up.
"$@" 9>&-
