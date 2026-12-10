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
# "base" (or 1) watches the local Solana validator, "er" the rollup, "both"
# runs one of each. That oracle runs as paywJiVATrVDLYLmowJqzG6MsaCt77L8WyTnBb2754t
# and answers only its own queues, GKE6d7iv8kCBrsxr78W3xVdjGLLLJnxsGiuzrsZCGEvb
# (index 0, the official crate's DEFAULT_TEST_QUEUE) and
# Sc9MJUngNbQXSXGP3F67KvKwVnhaYn6kcioxXNVowYT (index 1); never MagicBlock's
# default queue Cuj97ggrhhidhbu39TijNVqE74xvKJ69gDervRUXAxGh, which the base
# validator only holds a copy of. A program that pins the default queue needs
# a local-only build that asks the test queue (Chit's `local-vrf` feature).
# LOCAL_ROLLUP_L1_ARGS adds words to the local Solana validator's command.
# Every log is in LOCAL_ROLLUP_DIR (l1, er, qfs, vrf-base, vrf-er, cranker
# .log), at RUST_LOG (default info).
#
# Disk. The rollup preallocates 8.1 GB under LOCAL_ROLLUP_DIR (default
# ./.local-rollup): two 4 GiB files, executions.db and blockstore.db, in its
# first ledger superblock, written in full whatever the superblock length or
# the ledger's size-limit (AccountsDB itself takes a few MB). Neither a
# preload that turns fallocate into a sparse extend (the files do not go
# through glibc's fallocate) nor the ledger's size-limit makes them smaller
# (both measured 11 Dec 2026). Keep that on a real disk: on a tmpfs /tmp it
# eats RAM and can hit a quota. The local Solana validator's ledger then
# grows by its RocksDB write-ahead log, about 0.11 GB a minute from the
# start and about 0.17 GB once memtables flush (a 33-minute run);
# --limit-ledger-size (--limit-blockstore-size) caps shreds, not that log,
# and changed nothing. So the guard asks for 8.1 GB, plus 0.17 GB for each
# of LOCAL_ROLLUP_MINUTES (default 2: say how long a longer run lasts), plus
# the floor; LOCAL_ROLLUP_MIN_FREE_GB replaces the whole sum. During the run
# a watchdog stops it, command and validators, once free space falls under
# LOCAL_ROLLUP_FLOOR_MB (default 300), and the launcher exits 74: a disk
# that fills kills the rollup (StorageFull) and every build on the machine.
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
floor_mb=${LOCAL_ROLLUP_FLOOR_MB:-300}
minutes=${LOCAL_ROLLUP_MINUTES:-2}
free_mb() { echo $(($(df --output=avail -k "$dir" | tail -1) / 1024)); }
need_gb=${LOCAL_ROLLUP_MIN_FREE_GB:-$(awk -v m="$minutes" -v f="$floor_mb" 'BEGIN { printf "%.2f", 8.1 + 0.17 * m + f / 1024 }')}
if [ "$(free_mb)" -lt "$(awk -v gb="$need_gb" 'BEGIN { printf "%d", gb * 1024 }')" ]; then
  echo "local-rollup: needs $need_gb GB free under $dir (8.1 GB the rollup preallocates, 0.17 GB a minute for $minutes minutes, a $floor_mb MB floor), found $(awk -v mb="$(free_mb)" 'BEGIN { printf "%.2f", mb / 1024 }') GB" >&2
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

# Each process started here leads its own process group (setsid): a
# wrapper and its child go together.
pids=()
names=()
started() {
  pids+=("$1")
  names+=("$2")
}
stop() {
  for pid in "$@"; do kill -TERM -- "-$pid" 2>/dev/null || true; done
  for _ in $(seq 20); do
    alive=0
    for pid in "$@"; do kill -0 -- "-$pid" 2>/dev/null && alive=1; done
    [ "$alive" = 0 ] && break
    sleep 0.5
  done
  for pid in "$@"; do kill -KILL -- "-$pid" 2>/dev/null || true; done
}
cleanup() {
  # Ending the watchdog's sleep ends its loop (SIGPIPE: bash reports no
  # job killed by it).
  [ -n "${watchdog:-}" ] && pkill -PIPE -P "$watchdog" 2>/dev/null
  stop ${command_pid:+"$command_pid"} ${pids[@]+"${pids[@]}"}
  rm -rf "$dir/l1" "$dir/er" "$dir/cranker.json"
  # Say what is left, so callers need not hunt with pgrep.
  left=()
  for i in "${!pids[@]}"; do
    kill -0 -- "-${pids[$i]}" 2>/dev/null && left+=("${names[$i]} (process group ${pids[$i]})")
  done
  for port in 8899 8900 7799 7800 6699 6700 9797; do
    (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null && left+=("a listener on port $port")
  done
  if [ ${#left[@]} -eq 0 ]; then
    echo "local-rollup: stopped ${names[*]:-nothing}; nothing left running" >&2
  else
    echo "local-rollup: still running after cleanup: ${left[*]}" >&2
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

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

# shellcheck disable=SC2206 # extra validator arguments are words on purpose
l1_args=(${LOCAL_ROLLUP_L1_ARGS:-})

cd "$dir"
setsid mb-test-validator --reset --ledger "$dir/l1" ${programs[@]+"${programs[@]}"} ${l1_args[@]+"${l1_args[@]}"} >"$dir/l1.log" 2>&1 &
started $! l1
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
# The helpers' npm wrappers make an unset RUST_LOG "quiet" (vrf-oracle and
# the rollup), which left their logs empty. Each gets the level here; the
# caller's command keeps its own environment.
log_level=${RUST_LOG:-info}
RUST_LOG=$log_level setsid ephemeral-validator "$dir/er.toml" >"$dir/er.log" 2>&1 &
started $! er
wait_for http://127.0.0.1:7799 er
if [ -n "${LOCAL_ROLLUP_PRIVATE:-}" ]; then
  # The front door of a private rollup: reads pass only with a token whose
  # wallet the account's permission lists. Public on 6699, rollup behind it.
  RUST_LOG=$log_level setsid query-filtering-service --listen-addr 127.0.0.1:6699 --listen-addr-ws 127.0.0.1:6700 \
    --ephemeral-url http://127.0.0.1:7799 --ephemeral-url-ws ws://127.0.0.1:7800 >"$dir/qfs.log" 2>&1 &
  started $! qfs
  for _ in $(seq 30); do
    curl -s -m 2 -o /dev/null "http://127.0.0.1:6699/auth/challenge?pubkey=11111111111111111111111111111111" && break
    sleep 0.5
  done
fi
case "${LOCAL_ROLLUP_VRF:-}" in
  "") ;;
  1 | base | er | both)
    if [ "$LOCAL_ROLLUP_VRF" != er ]; then
      RUST_LOG=$log_level setsid vrf-oracle --rpc-url http://127.0.0.1:8899 --websocket-url ws://127.0.0.1:8900 >"$dir/vrf-base.log" 2>&1 &
      started $! vrf-base
    fi
    if [ "$LOCAL_ROLLUP_VRF" = er ] || [ "$LOCAL_ROLLUP_VRF" = both ]; then
      RUST_LOG=$log_level setsid vrf-oracle --rpc-url http://127.0.0.1:7799 --websocket-url ws://127.0.0.1:7800 >"$dir/vrf-er.log" 2>&1 &
      started $! vrf-er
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
  RUST_LOG=$log_level setsid hydra-cranker --ephemeral --rpc-url http://127.0.0.1:7799 --ws-url ws://127.0.0.1:7800 \
    --base-rpc-url http://127.0.0.1:8899 --keypair "$dir/cranker.json" --prometheus-port 9797 >"$dir/cranker.log" 2>&1 &
  started $! cranker
  for _ in $(seq 60); do
    curl -s -m 2 -o /dev/null http://127.0.0.1:9797/metrics && break
    sleep 0.5
  done
fi
cd "$OLDPWD"

# The command runs in its own process group, so the watchdog can stop it. It
# does not hold the lock; this script does until it has cleaned up.
run_started=$SECONDS
setsid "$@" 9>&- <&0 &
command_pid=$!
(
  exec 9>&-
  while sleep 2; do
    [ "$(free_mb)" -ge "$floor_mb" ] && continue
    echo "local-rollup: $(free_mb) MB free under $dir after $((SECONDS - run_started)) s, under the $floor_mb MB floor: stopping the run before the disk fills (exit 74)" >&2
    touch "$dir/stopped-for-disk"
    stop "${pids[@]}" "$command_pid"
    exit
  done
) &
watchdog=$!
status=0
wait "$command_pid" || status=$?
if [ -e "$dir/stopped-for-disk" ]; then
  rm -f "$dir/stopped-for-disk"
  exit 74
fi
exit "$status"
