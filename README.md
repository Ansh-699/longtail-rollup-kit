# rollup-kit

Shared plumbing for Solana programs that keep their state in a MagicBlock ephemeral rollup: a Pinocchio program, a Rust service that feeds it CoinGecko data, and a TypeScript client. It is extracted from Equinox v2, where the on-chain part runs on devnet today. Program state, opcodes, seeds, maths and UI stay in each product; this repository holds only what they would otherwise copy.

| Unit | Path | What it gives |
| --- | --- | --- |
| `rollup-kit` | `crates/rollup-kit` | On-chain, `no_std`, no allocator. Account layouts with checked loads, an instruction reader, hand-encoded MagicBlock calls, session keys, a reference value slot. Feature `per`: the official crate's private rollup, crank, VRF and token calls. |
| `rollup-kit-test` | `crates/rollup-kit-test` | LiteSVM harness that loads the built `.so`, with stand-ins for the programs LiteSVM does not have. |
| `feed-kit` | `crates/feed-kit` | Off-chain. CoinGecko client with a call budget, the reporter loop, a status endpoint, Solana signing and RPC without the SDK. |
| `rollup-kit-web` | `ts/` (package root) | TypeScript. Transactions, account decoding, session keys, signer adapters. |
| `counter` | `examples/counter` | The smallest program that uses every part of the kit. Copy its shape. |
| `sealed` | `examples/sealed` | Spike program for the private rollup through the `per` feature. |

## What is verified and what is not

On 12 Dec 2026 both examples ran on Solana devnet and hosted MagicBlock validators. See [signatures, readbacks and recovery](docs/devnet/README.md) and the [private rehearsal](scripts/spike-sealed.md). The earlier local checks are below. No mainnet transactions were sent.

| Claim | How it was checked |
| --- | --- |
| The hand-encoded delegation, commit, undelegate and ephemeral-account bytes match the official crates | `cargo test -p rollup-kit`: 17 encoding tests against `magicblock-delegation-program-api` 3.1.0 and `magicblock-magic-program-api` 0.10.1, plus 9 unit tests (11 with `--features per`) |
| The counter builds for SBF and every instruction runs, refusals included, its `Init` only by the upgrade authority, its board at a nonce | `cargo test -p counter --features runtime-tests`: 29 local-mode tests on the built `.so` |
| Delegate-on-create works against the real delegation program | 3 of the 17 rollup-mode tests, against a delegation program binary from the test fixtures of MagicBlock's validator repository (sha256 `2d6b859d…1718`, a July 2026 build; whether devnet runs the same build was not checked). They print a notice and pass when no binary is found |
| Commits, the commit action, commit-and-undelegate, the undelegate callback and ephemeral create and close are well-formed CPIs carrying the byte-checked data | The other rollup-mode tests, against **mocks** (see below) |
| The official `ephemeral-rollups-pinocchio` 0.18.2 builds for SBF under `no_std` and its permission, Hydra, VRF and token calls run without an allocator | `cargo build-sbf` of `examples/sealed`, and `cargo test -p sealed --features runtime-tests`: 20 tests, the calls against recorders, each pinned to the official crate's bytes or, where the kit builds the call itself, to what the deployed program accepted on the local rollup |
| On a real rollup: delegation on create, an ephemeral account and its rent, rollup writes staying off mainnet until a commit, a commit with its post-commit action, commit-and-undelegate, the top-up of a delegated fee payer | `scripts/local-rollup.sh ... -- node scripts/spike-counter.mjs ... --send`: 21 of 21 checks on 11 Dec 2026 (the board at a nonce, the committor's version 1 transaction read) against MagicBlock's own validators run **locally** (`@magicblock-labs/ephemeral-validator` 2.0.3: real delegation program, real Magic program). See "Spike 1" below for what a local run does not show |
| A sealed account: no wallet can read it or the transactions that touch it, and any wallet's transaction can still change it | `LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh ... -- node scripts/spike-sealed.mjs ... --send`: 14 of 14 checks against the local rollup and MagicBlock's query filtering service 0.1.3 |
| Anyone can block an account the rollup has not created yet by funding its address on Solana; a nonce in the address stops it | `LOCAL_ROLLUP_CRANKER=1 scripts/local-rollup.sh ... -- node scripts/spike-squat.mjs ... --send` on 11 Dec 2026: 8 of 8 at bcf32fb (an ephemeral account, a crank and a permission at fixed addresses all blocked), 13 of 13 at the nonce (refused with `AddressTaken`, made at a fresh nonce, untouched when funded afterwards). LiteSVM: the same refusals before the Magic program, Hydra or the permission program is called |
| A Hydra crank fires a scheduled instruction on its own, once an interval from one interval after it is made, and stops after its runs; a program cancels its crank and gets the rent back; only the crank can send that instruction; a wallet cannot pay for randomness inside the rollup | `LOCAL_ROLLUP_CRANKER=1 scripts/local-rollup.sh ... -- node scripts/spike-cranks.mjs ... --send`: 16 of 16 checks on 11 Dec 2026 against MagicBlock's local rollup, Hydra crank runner and VRF oracles |
| A stranger can delegate anyone's eata, balance and all, to a validator nobody runs, and give anyone's eata a permission (flag 0), whether it is on Solana or delegated; an eata deposited and delegated in one transaction leaves no window | `cargo test -p sealed --features runtime-tests --test espl_deployed`: 4 tests (and a fifth for the close's layout) in LiteSVM with the eSPL, delegation and permission programs of the validator package 2.0.3 (`ESPL_SO`, `DLP_SO`, `PERMISSION_SO` take other builds) |
| Ephemeral token accounts: a vault, an eata each for a wallet and a program's custodian PDA, deposits, delegation, a transfer inside the rollup, undelegation by the owner only, withdrawal, closing the empty eatas; the deployed sizes (eata 80 bytes, vault 65) and the three builders the official crate gets wrong | `LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh ... -- node scripts/spike-espl.mjs ... --send`: 15 of 15 checks on 11 Dec 2026, the wallet through `rollup-kit-web`, the custodian through `per::spl` by CPI |
| feed-kit's CoinGecko decoders for pools, pool composition, tokens and candles read the real responses | `cargo test -p feed-kit --test live -- --ignored` with a paid key: 3 of its 9 tests (`token_pools_then_pools_multi_with_composition`, `tokens_multi`, `pool_candles`) |
| feed-kit's client, budget, cache, reporter decisions and loop, status endpoint, the top-up's in-flight check, the private rollup's door login | `cargo test -p feed-kit`: 68 tests (43 unit, 22 client, 3 door), HTTP ones against local mock servers; the door login also against MagicBlock's door on a local private rollup (`-- --ignored`, 11 Dec 2026) |
| The TypeScript client reproduces the Rust side byte for byte, on `@solana/kit` 8.6.0 and 5.5.1 | `pnpm test`: 67 tests, run once on each version, 9 of them against `ts/fixtures/kit.json`, which a LiteSVM run writes; `pnpm typecheck` on both |
| The security checks are tested, not just present | 45 one-line mutations of the kit and the counter (drop a check, flip a flag); 44 made a test fail. The survivor changes the action compute budget, a parameter the tests take from the same constant. Round 4: 6 of `require_upgrade_authority` and 4 of the top-up's in-flight check, all killed. Round 5: 12 of the nonce pattern, the free-address checks and the close builder, and 3 of the launcher's queue, all killed |

Still unverified after the devnet checks

* The fee schedule beyond sponsored commits and mainnet behavior.
* A post-commit action needing more than its default compute budget.
* Ephemeral accounts: the 10,240 byte ceiling and whether they survive a rollup restart.
* Hardware attestation, the exact member count and hidden book contents on the hosted TEE, and VRF there.
* feed-kit's reporter against a live rollup, and its Rust top-up job on a cluster (the same instruction built in JavaScript works in the local run).
* The Mobile Wallet Adapter signer and sender on a device, the Privy and Wallet Standard signers against the real libraries, `execute` against a real RPC.

* New builds default to placeholder addresses. Use the matching program ID at build time for any deployment.

### The mocks

LiteSVM is one ledger with no rollup, no Magic program and no delegation program. `rollup-kit-test` embeds two small programs so that rollup-mode code executes at all. They are not the real programs.

* **Mock Magic program** (`mocks/magic`, loaded at the Magic program's address): logs every call with its data and each account's address, owner, signer and writable flags. Tests decode the log with the official crate and compare. For `CreateEphemeralAccount` it hands over an account the test staged with `Env::stage_ephemeral`. Loaded at any other address (`Env::load_recorder`) it only records.
* **Mock delegation program** (`mocks/dlp`): accepts `Delegate` in the real wire format after checking signers, seeds and the buffer address, and has one test-only instruction that calls the owner program's undelegate callback.

The test plays both layers of one ledger: `Env::enter_rollup` shows delegated accounts the way the rollup does (owned by the program), `Env::leave_rollup` the way mainnet does (owned by the delegation program), and `Env::run_actions` sends a scheduled action as a mainnet transaction.

The mocks caught one real bug while this was written: an instruction that called the Magic program without carrying its account. The byte encoding was right and the transaction would still have failed on devnet.

## Setup

Run every command from the repository root. You need Rust (tested with 1.100.0), the Agave CLI for `cargo build-sbf`, Node 24.10 or later, and pnpm 10.34.9, the version `package.json` names. `toolchain/runtime.env` pins Agave 4.2.1 and expects cargo-build-sbf 4.1.0 with platform-tools v1.54. Install it as CI does, `sh -c "$(curl --fail --location --proto '=https' --tlsv1.2 https://release.anza.xyz/v4.2.1/install)"`. The first `cargo build-sbf` downloads its platform-tools.

To share one target directory with every repository that uses the kit, first run the optional `export CARGO_TARGET_DIR="$HOME/.cache/cargo-target"`. The two `cargo build-sbf` lines build the programs with the same command shape as Equinox. `pnpm install` also builds `dist/` through its `prepare` script.

```sh
export CARGO_INCREMENTAL=0
export PATH="$HOME/.local/share/solana/install/active_release/bin:$PATH"

cargo build-sbf --manifest-path examples/counter/Cargo.toml --features bpf-entrypoint --sbf-out-dir target/deploy
cargo build-sbf --manifest-path examples/sealed/Cargo.toml --features bpf-entrypoint --sbf-out-dir target/deploy

cargo test -p rollup-kit
cargo test -p rollup-kit-test
cargo test -p counter --features runtime-tests
cargo test -p sealed --features runtime-tests
cargo test -p feed-kit

pnpm install
pnpm test
pnpm typecheck
bash scripts/secret-scan.sh
```

What each test command runs:

* `cargo test -p rollup-kit`: 9 unit tests and 17 encoding tests (11 unit tests with `--features per`).
* `cargo test -p rollup-kit-test`: 12 tests, the harness on itself.
* `cargo test -p counter --features runtime-tests`: 29 local-mode tests, 17 rollup-mode tests and 1 fixtures test. It needs `counter.so`.
* `cargo test -p sealed --features runtime-tests`: 20 tests, plus 5 against the deployed eSPL program. It needs `sealed.so`.
* `cargo test -p feed-kit`: 43 unit, 22 client and 3 door tests; 1 more door test and 9 live tests are ignored.
* `pnpm test`: 67 tests, on `@solana/kit` 8.6.0 and again on 5.5.1.
* `pnpm typecheck`: against both versions.

Without the validator package named below, 3 counter tests and 4 sealed tests skip and count as passed: add `-- --nocapture` to see `skipped:`. `REQUIRE_REAL_DLP=1` makes a missing delegation program (or eSPL or permission program) a failure, not a skip.

`cargo build-sbf` writes a program keypair next to each `.so` in `target/deploy`. That directory is gitignored and nothing reads those files: the examples take their id from `build.rs`.

The delegation program binary is not committed. The harness looks for it in `$DLP_SO`, then `target/deploy/dlp.so` of the repository under test, then `target/deploy/dlp.so` of this repository, then a globally installed `@magicblock-labs/ephemeral-validator` package. Install that package as CI does, `npm install --global @magicblock-labs/ephemeral-validator@2.0.3`: it also carries the eSPL and permission programs the `espl_deployed` tests load (`ESPL_SO` and `PERMISSION_SO` name other builds). Without these programs, 3 counter tests and 4 sealed tests print `skipped:` and count as passed. The test runner hides that line unless you add `-- --nocapture`, for example `cargo test -p sealed --features runtime-tests -- --nocapture`. With network access, the delegation program alone: `solana program dump DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh target/deploy/dlp.so --url devnet`.

After changing anything under `crates/rollup-kit-test/mocks`, run `bash scripts/build-mocks.sh`: the harness embeds the committed binaries in `crates/rollup-kit-test/fixtures`. After changing a layout, an error or an instruction the fixtures cover, run `pnpm generate:fixtures`.

Toolchain: `toolchain/runtime.env` holds Equinox's pins and what was actually installed. Everything above ran with cargo-build-sbf 4.5.0 and platform-tools v1.57; the examples were also built with Equinox's platform-tools v1.54 (`--tools-version v1.54`) and passed the same LiteSVM suites.

## Using the kit from a product repository

```toml
# programs/<product>/Cargo.toml
[lib]
crate-type = ["cdylib", "lib"]

[features]
bpf-entrypoint = []
runtime-tests = []

[dependencies]
rollup-kit = { path = "../../../rollup-kit/crates/rollup-kit" }
pinocchio = { version = "=0.11.2", default-features = false, features = ["cpi"] }
pinocchio-system = { version = "=0.6.1", default-features = false }
pinocchio-token = { version = "=0.7.0", default-features = false }   # if the program moves tokens

[dev-dependencies]
rollup-kit-test = { path = "../../../rollup-kit/crates/rollup-kit-test" }

# services/<product>d/Cargo.toml
feed-kit = { path = "../../../rollup-kit/crates/feed-kit" }
```

Copy this repository's `Cargo.lock` into the product before the first build: the same resolved versions mean the shared target directory is reused instead of rebuilt. Set `[profile.dev] debug = 0` and `[profile.test] debug = 0` and nothing else in those profiles, for the same reason. Copy `examples/counter/build.rs` for the program id.

```jsonc
// package.json of a client or app
"dependencies": { "rollup-kit-web": "file:../rollup-kit", "@solana/kit": "8.6.0" }   // or 5.5.1
```

Use `file:`, not `link:`: a linked copy brings its own `@solana/kit` and the branded address types stop matching. `dist/` is built by `pnpm install` in this repository and is not committed.

## Writing a program with the kit

`examples/counter/src/lib.rs` is one file and shows all of this. The numbers are its test names in `examples/counter/tests`.

**Entrypoint and dispatch.** The program owns the panic handler, the entrypoint (behind `bpf-entrypoint`, with `no_allocator!()`), its id and its opcodes. Route the undelegate callback before the opcode match:

```rust
if data.starts_with(&magicblock::EXTERNAL_UNDELEGATE_DISCRIMINATOR) {
    return magicblock::external_undelegate(program_id, accounts, data);
}
let (&tag, rest) = data.split_first().ok_or(Error::InvalidInstruction)?;
let data = &mut Reader(rest);
```

Keep opcodes below 196, the first byte of that discriminator.

**Accounts.** A `repr(C)` struct that starts with `disc: [u8; 8], version: u8, bump: u8`, padded by hand, with `unsafe impl Layout` and a compile-time size assertion. Create with `create_pda` then `init_header`; read with `load` and write with `load_mut`, which check owner, type, version, length and the PDA on every use.

**Local mode.** One field picks the mode, as Equinox's `Exchange.validator` does: all zeros means no MagicBlock call is made, so LiteSVM runs every instruction. Every check runs in both modes; only the CPIs sit behind `if config.rollup()`.

**Init only by the upgrade authority.** A one-time init that accepts any signer lets anyone init a fresh deploy first and own its configuration. The counter's `Init` takes the program's ProgramData account and calls `account::require_upgrade_authority(program_id, program_data, admin)` first; clients derive the account with `programDataPda(program)`. In LiteSVM, `Env::set_upgrade_authority(Some(key))` records the authority (LiteSVM loads programs with none); on the local rollup, load the program as `<id>=<so>@<authority>`.

**Delegate on create.** The creating instruction takes a delegation tail and calls `magicblock::delegate` with the account's seeds. Mainnet-only accounts (config, receipts, outcomes, sessions) are never delegated.

**Commit with an action.** `Settle` in the counter: change state, then `Commit::parse(rest, payer, &validator)?.commit_with_action(account, &payer_signer, program_id, &[opcode::RECORD], &[(address, writable), ...])`. The action is not atomic with the commit, so its target is permissionless, idempotent and reads only committed state (`load(..., true)` accepts the delegation program as owner): anyone can send it again.

**Session keys.** `session::open` and `session::close` are whole instruction handlers. An instruction that accepts a session reads the owner from the account and calls `session::authorize(program_id, signer, &owner, rest.first(), ACTION)`. An instruction that must not accept one derives the account from the signer instead, so a session key simply has no account there.

**A reference value.** Embed `reference::Slot` in a board account and call `slot.post(value, confidence, publish_time, now()?, &Caps::DEFAULT)` from the reporter's instruction; consumers check `slot.is_fresh(now, max_age)`. In rollup mode the board is an ephemeral account (`magicblock::create_ephemeral`) at `["board", nonce]`, the nonce kept by the sponsor (next rule), in local mode an ordinary one.

**Tests.** `tests/common/mod.rs` wraps `rollup_kit_test::Env` with one method per instruction that appends the tails when a validator is set. `runtime_local.rs` runs everything in local mode; `runtime_rollup.rs` loads a delegation program and the mock Magic program; `abi_fixtures.rs` writes the client fixtures.

**Addresses nobody can block.** Anyone can stop the rollup from ever creating an account whose address they can work out in advance: they send lamports to it on Solana (about 0.001 SOL), the rollup then shows a system account there, and the Magic program (ephemeral accounts), Hydra (cranks) and the permission program all refuse to create over it ("invalid account data for instruction", Spike 4), for as long as the lamports stay, and funding it again costs the stranger the same. Accounts created on Solana with `create_pda` are safe: it takes over a funded address. So every account the rollup creates gets a nonce:

1. The creating instruction takes the nonce in its data: 8 bytes the client picks at random for that transaction (`newNonce()`). `magicblock::read_nonce` refuses all zeros, so a parent can keep zeros for "not made yet".
2. The nonce is the account's last seed (`["board", nonce]`); a crank's seed ends with it (`crank::nonce_seed(base, &nonce)` puts it in the last 8 of the 32 bytes).
3. The same instruction writes the nonce into the account's parent: an account the rollup holds that the instruction writes anyway (the sponsor that pays the rent, a circle, a book). Not a mainnet-only account: a rollup transaction cannot write it, and a nonce written there first, or in an earlier rollup transaction, is public before the account exists. For a crank, keeping its address does as well (the program never signs for it).
4. Every reader (program, client, service, app) derives the address from the parent's nonce: `load::<T, 2>(view, &[SEED, &parent.nonce], ...)` in the program, `pda(program, ["board", nonce])` or `crankPda(sponsor, crankSeed(base, nonce))` in TypeScript. An instruction that reads the account takes the parent too, if it did not already.
5. A creation at an address someone funded is refused with `AddressTaken` (0x6B0A) before anything is created (`magicblock::require_free`, which `create_ephemeral`, the crank helpers and `acl::set_members` call), and the client sends again with a fresh nonce: `withFreshNonce(attempt)`. Never reuse a nonce: a failed transaction can show it.

It holds against someone who watches everything public: the nonce first appears in the transaction that creates the account, and the account exists once that transaction lands. Funding the address after that changes nothing in the rollup (Spike 4: the board took a post and the crank ran all its runs after their addresses were funded on Solana). What it does not cover: accounts made in separate transactions each need their own nonce (one made later at an already public nonce can be blocked); a permission's address follows from the account it guards, so seal an ephemeral account in the transaction that makes it (this follows from the above and was not run on its own), while a delegated account's permission is known once the account exists on Solana and can be blocked (Spike 4; `sealed`'s `Seal` is kept that way to show it; whether the permission program's Solana-side `CreatePermission` avoids it was not tried); and a rollup restart that drops ephemeral accounts (not seen locally) leaves the old nonce public, so the account is made again at a fresh one.

What it costs (LiteSVM, the counter, 11 Dec 2026): 8 bytes of instruction data in the creating call; 8 bytes in the parent per nonce (the counter's sponsor went from 24 to 32 bytes, 55,680 lamports more rent on Solana); one more account in each instruction that reads the account and did not take the parent before (the counter's `PostReference` went from 889 to 1,137 compute units and `Bump` from 755 to 1,014, loading the sponsor). Creating pays the bump search over the new seeds, 1,500 units a try and about two tries on average for a random nonce: the old fixed `["board"]` found its bump at the first try, the test's nonce `[9; 8]` at the third, so `InitBoard` went from 3,458 to 6,529 units in local mode and from 4,070 to 7,146 in rollup mode. What a product must store: one nonce per account the rollup creates (or per group it creates in one transaction), in that account's parent, and nothing for a crank whose address it already keeps.

Rules that are easy to get wrong:

* **An instruction must carry the account of every program it calls**, even though a CPI's own account list does not name it. The commit tail carries the Magic program, the delegation tail the delegation program; creating or closing an ephemeral account needs `magic_program` passed in, which is why those functions take it.
* A delegated account has at most 4 seeds of at most 32 bytes (without the bump). `encode_seeds` refuses more, because the undelegate callback could not take the account back.
* An account that is created by CPI and written in the same instruction, or delegated, is at most 10,240 bytes.
* The kit's errors are `0x6B00..=0x6BFF`. Keep the program's own outside that range.
* **In the rollup, pass read-only every account a rollup instruction does not write**, unless the rollup holds it (delegated or ephemeral): a writable account the rollup does not hold that stays unchanged makes the rollup refuse the whole transaction after the program succeeded (`InvalidWritableAccount`, "Immutable account ... has been modified"). A permission PDA is writable only in the call that creates or changes it (Chit, Broker).
* **A cranked instruction must not fail for timing.** Hydra retries a failed run within the next slots and parks the crank for good after 10 failures in a row (about 13 s), so an instruction that refuses when it is too early, too soon or its data too old loses every run left. Give the crank a quiet form that ends `Ok` with no change when nothing is due, and keep the refusals in the form everyone else sends (Buffer's `Sample`; the pattern is in `per::crank`'s docs).
* **Anyone can freeze anyone's ephemeral token account** (MagicBlock's ephemeral SPL program, found by Broker's review, 11 Dec 2026). The deployed program takes any payer for `DelegateEphemeralAta`, for any owner's eata and any validator, and for `CreateEphemeralAtaPermission` with flag 0 and `DelegateEphemeralAtaPermission`, on an eata on Solana or one already delegated. So a stranger can (1) delegate an eata that holds a balance to a validator nobody runs, and only that validator could ever hand it back: the owner can never withdraw on Solana again; (2) give an eata a permission, after which the private rollup's door hides it and answers HTTP 403 to every transaction that touches it (Broker, local private rollup). `examples/sealed/tests/espl_deployed.rs` shows both in LiteSVM against the programs in the validator package 2.0.3 (Broker found its eSPL program identical to devnet's; the delegation succeeded against mainnet's eSPL and delegation program too); re-run it against any build MagicBlock ships with `ESPL_SO`, `DLP_SO` and `PERMISSION_SO`. Nothing was sent to a cluster, and LiteSVM has none of a cluster's configuration accounts, so a live setting could still refuse. Reporting it to MagicBlock is the owner's decision. What a program can still do: **never leave a balance in an undelegated eata longer than it must.** A delegated eata cannot be delegated again, so deposit and delegate in the same transaction (the same test: no window), and withdraw as soon as an undelegation lands. Against (2) a program can do nothing: a permission it did not make is out of its reach (whether the owner's `ResetEphemeralAtaPermission` undoes one in the rollup was not tried), so a flow that needs an eata readable through the door can be stopped by anyone.
* **A crank that may need cancelling has a delegated account as its authority** (its sponsor or fee payer PDA), because the refund goes to the authority and the rollup refuses to credit a wallet it does not hold (`InvalidAccountForFee`). The program cancels with `crank::cancel`.
* Commits cost the payer a fee once MagicBlock's free allowance for the account is used up: commit on outcomes, not on a timer.
* A reference value in a few atoms cannot move, since the cap is in bps of an integer. Pick a scale that keeps values large.

## API

### rollup-kit

`pinocchio` and `pinocchio_system` are re-exported. `seeds!(a, b, &bump)` builds the `[Seed; N]` of a PDA signer.

`Error` (`repr(u32)`, converts to `ProgramError::Custom`): `InvalidInstruction 0x6B00`, `InvalidAccount`, `AlreadyInitialized`, `ArithmeticOverflow`, `Unauthorized`, `MagicBlockInvalidAccount`, `InvalidValue`, `ConfidenceTooWide`, `StalePost`, `MoveTooLarge 0x6B09`, `AddressTaken 0x6B0A` (an address the rollup is to create an account at holds lamports someone sent it: send again at a fresh nonce).

**`account`**

| Item | |
| --- | --- |
| `unsafe trait Layout { const DISC: [u8; 8]; const VERSION: u8 = 1; const LEN: usize = size_of::<Self>(); }` | Override `LEN` for an account with a tail after the header struct |
| `bytes(view) -> &[u8]`, `bytes_mut(view) -> &mut [u8]` | Raw data; the caller has checked the accounts are distinct |
| `cast::<T>(data) -> Result<&T>`, `cast_mut` | Checks length, discriminator, version, alignment |
| `check_pda(view, &seeds, program_id)` | Against the bump stored at byte 9 |
| `load::<T, N>(view, &seeds, program_id, delegated_ok) -> Result<&T>` | Owner, type, PDA. `delegated_ok` also accepts the mainnet copy of a delegated account |
| `load_mut::<T, N>(view, &seeds, program_id) -> Result<&mut T>` | Also requires writable and owned by the program |
| `create_pda(payer, account, space, owner, &[signer])` | Takes over a pre-funded address |
| `init_header::<T>(data, bump) -> Result<&mut T>` | Refuses data that already has a discriminator |
| `close_account(account, destination)`, `now() -> Result<i64>` | |
| `require_upgrade_authority(program_id, program_data, authority)` | For a one-time init: `authority` signs and is the upgrade authority recorded in `program_data`, the program's ProgramData account. Wrong ProgramData is `InvalidAccount`, not signing `MissingRequiredSignature`, another key or upgrades disabled `Unauthorized` |
| `program_data_address(program_id)`, `UPGRADEABLE_LOADER_ID`, `PROGRAM_DATA_METADATA_LEN` | The PDA of `[program_id]` under `BPFLoaderUpgradeab1e11111111111111111111111`; 45 bytes of state before the program |

**`reader`**: `Reader(&[u8])` with `u8`, `u16`, `u32`, `u64`, `i64`, `key`, `array::<N>`, `slice(len)`, `end()`. Every read fails with `InvalidInstruction` when the data runs out.

**`magicblock`**

| Item | |
| --- | --- |
| `DELEGATION_PROGRAM_ID`, `MAGIC_PROGRAM_ID`, `MAGIC_CONTEXT_ID`, `EPHEMERAL_VAULT_ID` | |
| `DelegationTail::parse(accounts)` | `[buffer (w), record (w), metadata (w), delegation_program, this_program]`, `DelegationTail::LEN` = 5 |
| `delegate(program_id, account, seeds, &account_signer, payer, system_program, &tail, &validator)` | `seeds` without the bump |
| `Commit::parse(accounts, payer, &validator)` | `[magic_context (w), fee_vault (w), magic_program]`, `Commit::LEN` = 3. `payer` is the program's delegated fee payer |
| `commit.commit(account, &payer_signer)`, `commit.commit_payer(&payer_signer)` | |
| `commit.commit_two(first, second, &payer_signer)` | One intent that commits two accounts (`second` may be the fee payer itself): one commit instead of two |
| `commit.commit_and_undelegate(first, Option<second>, &payer_signer)` | One or two accounts |
| `commit.commit_with_action(account, &payer_signer, &destination, data, &[(&address, writable)])` | One action, at most 64 bytes of data (Equinox: 16) and 12 accounts, 120,000 compute units, paid from the escrow `["balance", payer, 255]` under the delegation program |
| `create_ephemeral(sponsor, account, vault, magic_program, data_len, &signers)` | Sponsor and account both sign. Refuses an address someone funded (`AddressTaken`): give the account a nonce |
| `Nonce` (`[u8; 8]`), `read_nonce(&mut Reader)`, `require_free(account)` | The creator's nonce (all zeros refused, `InvalidValue`); `AddressTaken` for a system account holding lamports and no data, what a stranger's transfer leaves. "Addresses nobody can block" |
| `close_ephemeral(sponsor, account, vault, magic_program, &sponsor_signer)` | |
| `ephemeral_rent(len) -> u64` | `(len + 60) * 32`, what Equinox funds a sponsor with |
| `external_undelegate(program_id, accounts, data)` | The callback; only the delegation program's PDA-signed buffer passes |
| `fee_vault_address(&validator)`, `parse_seeds`, `encode_seeds`, `encode_delegate_data`, `encode_commit`, `encode_commit_and_undelegate`, `encode_commit_with_action`, `encode_create_ephemeral`, `encode_close_ephemeral` | The encoders the tests byte-check |

**`session`**

| Item | |
| --- | --- |
| `Session { actions: u8, owner, key, expires_at: i64 }` | 104 bytes, PDA `["session", owner, key]`, discriminator `RKSESSN_`, never delegated |
| `open(program_id, accounts, data, allowed_actions, max_seconds)` | `[owner (s,w), session (w), system_program]`, data `key [32], expires_at i64, actions u8` |
| `close(program_id, accounts)` | `[owner (s,w), session (w)]`; returns the rent |
| `authorize(program_id, signer, &owner, Option<session>, action)` | Passes for the owner's own signature, or a live session of this owner for this signer that grants every bit of `action` |

**`reference`**

| Item | |
| --- | --- |
| `Slot { value: i64, confidence: u64, publish_time: i64, sequence: u64 }` | 32 bytes, embed it |
| `Caps { max_confidence_bps, max_future_seconds, move_base_bps, move_bps_per_second, move_max_bps }` | `Caps::DEFAULT` is Equinox's: 1%, 2 s, 0.5% plus 0.1% a second, 10% at most |
| `max_move_bps(elapsed_seconds, &caps)`, `check_post(&previous, value, confidence, publish_time, now, &caps) -> Result<(), Error>` | |
| `slot.post(value, confidence, publish_time, now, &caps)`, `slot.is_fresh(now, max_age)` | |

**`per`** (cargo feature `per`). Re-exports of the official `ephemeral-rollups-pinocchio` 0.18.2 as `per::sdk`, with `per::vrf` as it is, and:

| Item | |
| --- | --- |
| `acl::seal(account, permission, payer, vault, magic_program, permission_program, &signers)` | A private ephemeral permission with an empty member list |
| `acl::set_members(..., private, &members, &signers)` | The same with up to 8 members |
| `acl::{CreateEphemeralPermission, UpdateEphemeralPermission, CloseEphemeralPermission, Member, MemberFlags, permission_pda_from_permissioned_account, PERMISSION_PROGRAM_ID}` | Official types |
| `crank::schedule(sponsor, crank, vault, magic_program, hydra_program, seed, authority, interval_slots, ScheduledIx, &signers)` | One instruction, forever, on an ephemeral Hydra crank, the first run one interval from now |
| `crank::schedule_runs(..., interval_slots, runs, ScheduledIx, &signers)` | The same, `runs` times |
| `crank::schedule_at(..., authority, start_slot, interval_slots, remaining, ScheduledIx, &signers)` | The first run at `start_slot` (refused if already past), `remaining` 0 = forever |
| `crank::cancel(authority, crank, vault, magic_program, hydra_program, &signers)` | Hydra closes the crank and refunds `(len + 60) * 32` lamports to the authority, which signs. In the rollup the authority must be a delegated account of the program (the sponsor PDA): a wallet cannot take the refund there |
| `crank::{require_hydra_crank, crank_address, ScheduledIx, SchedMeta, HYDRA_EPHEMERAL_PROGRAM_ID}` | A scheduled instruction has no signers and proves its caller from the instructions sysvar |
| `crank::nonce_seed(base, &nonce)` | `base` with its last 8 bytes replaced by the nonce: a crank address nobody can know before it exists. The schedule helpers refuse a funded crank address (`AddressTaken`), and `acl::seal` / `set_members` a funded permission address |
| `spl::{InitializeEphemeralAta, InitializeGlobalVault, DepositSplTokens, UndelegateEphemeralAta, ...}` | The official builders the deployed program accepts, re-exported. `UndelegateEphemeralAta`'s `payer` must be the eata's owner |
| `spl::DelegateEphemeralAta` | The kit's own: the payer writable (the official one passes it read-only and the delegation fails with "writable privilege escalated"). Same fields as the official |
| `spl::WithdrawSplTokens { owner, eata, vault, mint, vault_ata, destination, token_program, amount }` | The kit's own: the owner first, signing (the official one puts its signer sixth and is refused) |
| `spl::CloseEphemeralAta { owner, eata, recipient }` | The kit's own: `[owner (s), eata (w), recipient (w)]`, an empty eata on Solana, its rent to `recipient` (the official one has the owner read-only and a payer signing, and is refused) |
| `spl::EphemeralAta` (80 bytes: owner, mint, amount at 64, bump at 72), `spl::GlobalVault` (65 bytes: mint, token account, bump) | `LEN`, `find_pda`, `try_from_bytes`; the official sizes are 72 and 32 |

The feature turns on pinocchio's `alloc` and `account-resize` for the whole build. The official crate needs a global allocator to exist; `no_allocator!()` is enough for the calls above.

### rollup-kit-test

```rust
let mut env = Env::new(ID, program_so!("counter"));   // $SBF_OUT_DIR, else ../../target/deploy
```

| Item | |
| --- | --- |
| `env.svm`, `env.program_id`, `env.payer`, `env.now`, `env.sent` | `payer` holds 1,000 SOL; `sent` is every instruction sent to the program |
| `program_data()`, `set_upgrade_authority(Option<Address>)` | The program's ProgramData account; set or remove its upgrade authority (removing leaves the old address after the cleared tag, as the loader does) |
| `send(ix, &[&signer, ..])`, `send_all(&[ix], signers)`, `send_payer(ix)` | `Result<TransactionMetadata, String>`; the first signer pays |
| `ix(data, accounts)`, `pda(&seeds)`, `funded(keypair)`, `set_time(now)` | |
| `install(address, data, owner)`, `data`, `set_data`, `set_owner`, `owner`, `lamports`, `exists`, `get::<T: Layout>` | |
| `create_mint(mint, decimals)`, `mint_to(&mint, &owner, amount) -> ata`, `ata(&owner, &mint)`, `token_balance(&account)` | SPL Token, which LiteSVM bundles |
| `add_program(id, path)`, `load_delegation_program() -> bool`, `load_mock_delegation_program()`, `load_mock_magic_program()`, `load_recorder(id)` | |
| `delegation_tail(&account)`, `commit_tail(&validator)`, `is_delegated`, `enter_rollup(&[..])`, `leave_rollup(&[..])` | |
| `stage_ephemeral(address, len)` | Before an instruction that creates an ephemeral account against the mock |
| `squat(address)` | What a stranger can do to any address: a system account with no data holding the rent-exempt minimum. A rollup create there is refused with `AddressTaken` |
| `load_espl_programs()`, `magicblock_so(var, file)`, `ESPL_PROGRAM`, `PERMISSION_PROGRAM`, `ESPL_DUMP`, `PERMISSION_DUMP` | MagicBlock's ephemeral SPL and permission programs from `ESPL_SO` / `PERMISSION_SO`, else beside the delegation program in the validator package; false (or a panic under `REQUIRE_REAL_DLP`) when missing |
| `magic_calls(&meta)`, `recorded_calls(&meta, &program)` -> `Vec<MagicCall>` | `call.data`, `call.accounts`, `call.instruction()`, `call.bundle()`, `call.committed()`, `call.undelegated()`, `call.actions()` |
| `run_actions(&call)`, `mock_undelegate(&account, &seeds)` | |
| `w`, `r`, `ws`, `rs`, `assert_err(result, error)`, `code(error)`, `read::<T>(bytes)`, `so_path`, `dlp_so` | `assert_err` takes a kit error, a program's own error or a built-in `ProgramError` |

### feed-kit

| Module | |
| --- | --- |
| `plan` | `Plan::from_env()` (`COINGECKO_PLAN`, `COINGECKO_API_KEY`), `with_base(url)`, `header()`, `redact(text)`. `Debug` hides the key |
| `client` | `Client::new(plan, budget)`, `get::<T>(path, &query)`: 15 s timeout, three retries on 429, 5xx and network errors, backoff 1, 2, 4 s, `Retry-After` honoured. Failures read `<name> <path>: ...`, the name "CoinGecko" unless `named("Jupiter")` for a client pointed at another API. Typed: `simple_price`, `coins_markets`, `onchain_pools_multi`, `onchain_token_pools`, `onchain_tokens_multi`, `pool_ohlcv`. `unix_from_rfc3339` |
| `budget` | `Budget::new(per_minute, monthly)` or `from_env(kind)` (`CG_PER_MINUTE`, `CG_MONTHLY_BUDGET`); `plan(&[Poll])` refuses at startup a polling plan over the month or the minute; `acquire()` spaces requests and fails once the month is spent; `status()` |
| `cache` | `Cache::new(ttl)`: in memory, never longer than 24 hours |
| `reference` | `Reading`, `index_target`, `next_price`, `allowed_move_bps`, `chain_confidence`, `landed`, `decide` |
| `reporter` | `Reporter::new(chain_url, send_url, key, account, slot_offset, config)`, `step(&mut passes, &compute, &encode)`, `run(compute, encode)`, `status()`. `ReporterConfig::from_env(scale, caps)` reads `POST_WHEN_AGE_S`, `POST_WHEN_MOVED_BPS`, `SOURCE_MAX_AGE_S` |
| `status` | `router(status_fn, last_landed_fn, max_silence_s)`: `/status` and `/healthz`, which answers 503 after `max_silence_s` without a landed post (at least twice the reporter's longest gap between posts); `healthy(now, started, last, max_silence_s)`; `serve(addr, router)`. Add a service's own routes with `merge` or `nest` |
| `solana`, `rpc`, `topup` | Lifted from the Equinox market maker: base58, PDAs, legacy transaction signing; JSON-RPC and the signature websocket; `door_login(door, &key)` and `door_rpc(door, &key)`, the private rollup's front door (Broker's agent, checked against MagicBlock's door on a local private rollup); the delegated fee payer top-up, which sends nothing more while one it sent is in flight (until the rollup balance rises, it fails on Solana, or `IN_FLIGHT`, 90 s, passes) |

Before starting a live reporter, read the validator from the program configuration and call `rpc.require_rollup(&validator).await?` on the destination. This rejects local mode, fallback senders and an RPC whose `getIdentity` fails or returns another validator. A matching identity checks routing only. Confirm data permissions and retention separately. Use invented prices for single-ledger tests.

`compute` returns a `Reading { value, confidence, as_of, degraded, reasons }`; `encode` turns a `Post { value, confidence, publish_time }` into the product's own post instruction. Enable `feed-kit/ws` to call `Client::stream_prices` for 1 to 100 CoinGecko IDs. It authenticates in the Pro header, subscribes to CGSimplePrice in USD and charges one shared budget credit per ten text responses, rounding up. The caller receives the source time and handles reconnects after an error or 45 seconds without a valid quote. Run `cargo test -p feed-kit --features ws` for the local WebSocket and REST tests. The paid WebSocket endpoint still needs a live check.

### rollup-kit-web

| Module | |
| --- | --- |
| `execute` | `buildTransaction(rpc, feePayer, instructions)`, `execute(rpc, wallet, instructions, { chain, explain, pollMs, resendEvery, timeoutMs })`, `SigningWallet`, `TxFailure`; `sendWithWallet(rpc, wallet, instructions, { ...options, signOnly })` for a `SendingWallet` that signs and sends itself (from the blockhash's slot; a wallet answering `METHOD_NOT_FOUND`, -32601, signs only through `signOnly`); `confirmSignature(rpc, signature, { explain, pollMs, timeoutMs, started })` waits for a transaction someone else sent |
| `accounts` | `fetchAccounts(rpc, keys)` (chunks of 100), `tryDecode`, `View`, `view(bytes, size, disc)`, `decodeSession`, `decodeSlot(bytes, offset)` |
| `instructions` | `Data` (the mirror of `Reader`), `instruction`, `r`, `w`, `rs`, `ws`, `pda`, `addressBytes`, `delegationTail(account, program)`, `commitTail(validator?)`, `delegationPdas`, `feeVaultPda`, `actionEscrowPda`, `ataPda`, `programDataPda`, the program ids |
| `session` | `createSession(program, owner, seconds)`, `sessionSigner`, `sessionPda`, `openSessionInstruction`, `closeSessionInstruction`, `sessionActive`, `actor` |
| `signers` | `embeddedSolanaWallet(user?.linkedAccounts, wallets)`, `privySigner(signTransaction, wallet)`, `walletStandardSigner(wallet, account)`, `mobileWalletSigner({ transact, address, identity })`, `mobileWalletSender({ transact, address, identity })` (Mobile Wallet Adapter's `signAndSendTransactions`, the method every 2.0 wallet offers), `keyPairSigner`, `noSigner` |
| `errors` | `KIT_ERRORS`, `programError(failure, table)`, `customCode(failure)` (the custom error code as a number, from a thrown `send` error, a decoded transaction error or text) |
| `nonce` | `newNonce()` (8 random bytes, never all zeros), `crankSeed(base, nonce)`, `crankPda(sponsor, seed)`, `withFreshNonce(attempt, tries = 3)` (a fresh nonce for each try while the program answers `AddressTaken`), `ADDRESS_TAKEN`, `NONCE_SIZE`, `HYDRA_EPHEMERAL_PROGRAM_ID` |
| `espl` | `initializeGlobalVault`, `initializeEphemeralAta`, `depositSplTokens`, `delegateEphemeralAta` (payer writable), `undelegateEphemeralAta` (the owner signs), `withdrawSplTokens` (owner first), `closeEphemeralAta` (the owner signs, an empty eata), `eataPda`, `globalVaultPda`, `globalVaultTokenPda`, `decodeEata`, `decodeGlobalVault`, `EATA_SIZE` 80, `GLOBAL_VAULT_SIZE` 65, `Espl` |
| `rollup-kit-web/scripts` | `options`, `loadSigner`, `rpcFor`, `send(o, rpc, label, instructions, payer, extra?, log?, logsFrom?)` (a dry run unless `--send`; a failure throws with `signature`, `err`, `code` and `logs`, the logs read on `logsFrom` when `rpc` gives none), `fetchTx(rpc, signature)` (versions up to 1), `customCode`, `accountBytes`, `banner`, `login(door, signer)` (a private rollup's front door) |

No React and nothing program-specific. `@solana/kit` is a peer dependency, `^5.5.1 || ^8.6.0`: the package builds against 8.6.0, and `pnpm test` and `pnpm typecheck` run every test and the type check against both 8.6.0 and 5.5.1 (installed as `@solana/kit-5`; `SOLANA_KIT=5` and `tsconfig.kit5.json` select it). The scripts and spikes run on whichever the repository installs, 8.6.0 here.

### Added in round 2

Additions only; nothing above changed its name, signature or bytes.

| Where | What |
| --- | --- |
| `rollup-kit::magicblock` | `Commit::commit_and_undelegate_with_action` (and its encoder, byte-checked against the official crate): hand an account back and run an action on mainnet after it. A test commits with the fee payer as the committed account |
| `rollup-kit::per` | `crank::schedule_runs`: a crank that stops after a set number of runs |
| `rollup-kit::reader` | `Reader::i32` |
| `rollup-kit-test` | The real delegation program is looked for in `DLP_SO`, the calling repository's `target/deploy/dlp.so`, the kit's, then the copy shipped in the globally installed `@magicblock-labs/ephemeral-validator` package. `REQUIRE_REAL_DLP=1` turns a missing binary into a failure instead of a skip: set it in CI |
| `feed-kit::client` | A `User-Agent` on every request (the keyless API answers 403 without one); `Client::with_header` for a proxy's token; `from_json` and `list_from_json` on `Pool`, `Token`, `Trade`, `TokenInfo`, `MarketChart`, `DerivativeTicker`, so fixtures decode without HTTP; typed `simple_prices` (several currencies), `onchain_pool_trades`, `onchain_token_info`, `market_chart`, `derivatives` |
| `feed-kit::reporter` | `Reporters`: several slots in one loop, each in its own transaction, a failing slot backing off alone |
| `feed-kit::solana` | `Keypair` is `Clone` and has `sign_message` (the private rollup's login signs a challenge) |
| `rollup-kit-web` | `Data.i32`; `computeUnitLimit`, `computeUnitPrice`; `transferInstruction`; `topUp` and `topUpRentPoolPda` (the delegated fee payer top-up); `signForRelay`, `decodeRelayRequest`, `coSign` (fee payer other than the signer); `createMintInstructions`, `createAtaInstruction`, `mintToInstruction`; `sendSigned` |
| `scripts/lib.mjs` | `createMint`, `createTokenAccount`, `mintTo` |

Every feed-kit decoder is checked against the live API by `cargo test -p feed-kit --test live -- --ignored` (9 tests, passed on 10 Dec 2026 with a paid key).

### Changed in round 4 (11 Dec 2026)

What a product must change is in the last column.

| Where | What | A product |
| --- | --- | --- |
| `per::crank::schedule`, `schedule_runs` | The first run is one interval after the slot the crank is made in. They sent start slot 0, so a crank made at rollup slot S ran about S / interval times back to back first | Chit (`round.rs`, `schedule_runs`): nothing to change; its tick crank no longer fires twice at schedule time. Buffer (`series.rs`, `schedule_sample`): it calls `crank::ephemeral::create` with `start_slot: 0`, the same burst; call `crank::schedule_runs` (same seed, authority, interval and runs) |
| `per::crank::schedule_at` (new) | An explicit first run and number of runs (0 = forever), Depthmark's `schedule_crank_at` arguments in the same order; a first run already past is refused with `InvalidValue` | Depthmark: delete `kit_gaps.rs` and call `crank::schedule_at` where it called `schedule_crank_at`. Broker (`sealed.rs`, `open_auction`): replace its own checks and `crank::ephemeral::create` with `crank::schedule_at` (authority zero, its start slot, `CLEAR_RETRY_SLOTS`, `CLEAR_ATTEMPTS`) |
| `scripts/local-rollup.sh` | One run at a time: a lock outside every repository, waiting up to `LOCAL_ROLLUP_WAIT` seconds (exit 75 when it gives up) | Nothing; a waiting caller prints whose run it waits for |
| `scripts/local-rollup.sh` (disk, logs) | The free-space guard is 8.1 GB + 0.17 GB a minute of `LOCAL_ROLLUP_MINUTES` (default 2) + `LOCAL_ROLLUP_FLOOR_MB` (default 300); `LOCAL_ROLLUP_MIN_FREE_GB` still replaces the sum. A watchdog stops a run whose free space falls under the floor and the launcher exits 74. The caller's command runs in its own process group (stdin kept). The rollup, door, oracles and cranker log at `RUST_LOG` (default info; the oracle's wrapper made it "quiet"). The VRF text names the queues the local oracle serves. Cleanup ends with "nothing left running" or what is. `LOCAL_ROLLUP_L1_ARGS` adds words to the local Solana validator. A sparse preload was tried and dropped (see Spike 1) | Set `LOCAL_ROLLUP_MINUTES` to a run's length when it is over 2 minutes (Buffer's full fixing run: 35, about 14.4 GB free); treat exit 74 as "not enough disk", not a failed check. Chit: the local-vrf feature stays; its `RUST_LOG=info` export is no longer needed for the oracle's log |
| `magicblock::Commit::commit_two` (new), `encode_commit_indices` | One commit intent for two accounts, byte-checked against the official crate and run on the local rollup (the counter's `Checkpoint`). The Magic program takes several accounts in one intent (`Standalone(Vec<u8>)`) and the official crate builds commits over a slice of accounts | Buffer (`CheckpointUser`): `commit.commit_two(user, ticket, ..)` instead of two `commit` calls, one commit fee instead of two |
| `feed-kit::topup::TopUp` | A top-up in flight is not sent again: `check` waits until the rollup balance rises above its level when sent, Solana reports it failed, or `IN_FLIGHT` (90 s, a blockhash's life) passes | Nothing; Depthmark's `depthmarkd` (the one user) gets it as it is |
| `rollup-kit-web` and the scripts | Built against `@solana/kit` 8.6.0; the peer range is `^5.5.1 \|\| ^8.6.0` and every test and the type check run on both. `decodeRelayRequest` refuses a version 1 message (kit 8 decodes them; they carry no instruction list) | Nothing is required: a product on 5.5.1 keeps working. Moving a product to 8.6.0 (part 2, step 5) needs only its own code checked; the kit's scripts already run on 8.6.0 (every spike passed on it, 11 Dec 2026) |
| `per::spl` | No longer the official module as it is: the official builders the deployed program accepts, plus the kit's `DelegateEphemeralAta` (payer writable) and `WithdrawSplTokens` (owner first; fields `owner, eata, vault, mint, vault_ata, destination, token_program, amount`), and `EphemeralAta` / `GlobalVault` with the deployed sizes (80 and 65; `LEN`, `find_pda`, `try_from_bytes`) | Broker: delete `sealed::deployed` and use `spl::DelegateEphemeralAta` and `spl::WithdrawSplTokens`; `spl::EphemeralAta::LEN` is now 80, so the 72-byte lower bound becomes the exact size, and `EphemeralAta::try_from_bytes(..).amount` replaces reading bytes 64..72 |
| `rollup-kit-web` `espl` (new) | Broker's builders, moved: `initializeGlobalVault`, `initializeEphemeralAta`, `depositSplTokens`, `delegateEphemeralAta`, `undelegateEphemeralAta`, `withdrawSplTokens` (optional `destination`), the PDAs, `decodeEata`, `decodeGlobalVault` | Broker: delete `clients/broker/src/espl.ts` and import these; the argument `user` is now `owner` in `initializeEphemeralAta`, `depositSplTokens` and `delegateEphemeralAta` |
| `scripts/lib.mjs` `send` | A failure's message prints the error's integers as numbers (`"Custom":28690`, was `"Custom":"28690"`), and the thrown error carries `signature`, `err`, `code` (a number or null) and `logs`; an eighth argument `logsFrom` (an RPC) is read for the logs when the one sent through returns none, as a private rollup's door does. `customCode(failure)` is exported here and from `rollup-kit-web` | Buffer (`scripts/local-e2e.mjs`, the `"Custom":"?(\d+)` parse), Chit (`scripts/local-e2e.mjs`, `refusal`), Depthmark (`scripts/local-e2e.mjs`, `UNAUTHORIZED` and `MISSING_PAGE`), Broker (`scripts/local-e2e.mjs` `refused` and `rollupLogs`, `scripts/devnet-e2e.mjs`): read `error.code` or `customCode(error)` instead of matching text, and pass the rollup's own RPC as `logsFrom` to door sends instead of a hand-made fallback |
| `scripts/lib.mjs` `login(door, signer)` (new) | The private rollup's challenge login | Chit, Broker: may replace their own `login` |
| `per::crank::cancel` (new) | Cancels a crank, the refund to its authority, checking the vault and the Magic and Hydra programs. The crank docs now say how Hydra runs, retries and parks a crank, with the quiet pattern | Depthmark (`level.rs`, `cancel_crank`): replace the address checks and `crank::ephemeral::cancel(payer, crank, payer, vault, magic, ..)` with `crank::cancel(payer, crank, vault, magic, hydra, ..)`. Buffer (`series.rs`): its crank's authority is the keeper wallet, which cannot cancel in the rollup; make it the checkpoint PDA if the crank must ever be cancelled |
| `per::acl` docs | A writable account the rollup does not hold that stays unchanged makes the rollup refuse the transaction; a permission PDA is writable only in the call that creates or changes it | Nothing new: Chit (1321eee) and Broker (d5b960f) already follow it |
| `account::require_upgrade_authority` (new), `program_data_address`, `UPGRADEABLE_LOADER_ID`; `rollup-kit-test` `Env::program_data`, `Env::set_upgrade_authority`; `rollup-kit-web` `programDataPda`, `UPGRADEABLE_LOADER_ID` | A one-time init can require the program's upgrade authority. The counter's `Init` does (it now takes `program_data` after `system_program`) | Add `program_data` to the init instruction and call the helper first; in LiteSVM set the authority before init; on the local rollup load the program as `"<id>=<so>@<authority keypair>"` and sign init with that keypair (a program loaded as `<id>=<so>` has upgrades disabled, so its init is refused) |

### Changed in round 5 (11 Dec 2026)

What a product must change is in the last column.

| Where | What | A product |
| --- | --- | --- |
| `magicblock::create_ephemeral`, the `per::crank` schedule helpers, `per::acl::seal` and `set_members` | Refuse an address someone funded on Solana (a system account with lamports and no data) with the new `Error::AddressTaken` (0x6B0A) before the Magic program, Hydra or the permission program is called; those programs answered "invalid account data for instruction" and the account could not be made while the lamports stayed. New: `magicblock::{Nonce, read_nonce, require_free}`, `crank::nonce_seed`; `rollup-kit-test` `Env::squat`; `rollup-kit-web` `newNonce`, `crankSeed`, `crankPda`, `withFreshNonce`, `ADDRESS_TAKEN`, `NONCE_SIZE`, `HYDRA_EPHEMERAL_PROGRAM_ID`, `AddressTaken` in `KIT_ERRORS`. See "Addresses nobody can block" | Nothing breaks: a create at a free address is unchanged, `stage_ephemeral` still works, no product matches the kit's errors without a wildcard. Every product moves each account the rollup creates, and each crank seed, to a nonce kept in a parent the creating instruction writes, and its clients derive the addresses from it (part 2). A LiteSVM test of the block: `env.squat(address)` then the create, expecting `KitError::AddressTaken` |
| `per::spl::CloseEphemeralAta` (now the kit's own), `rollup-kit-web` `closeEphemeralAta`, `Espl.CLOSE_EPHEMERAL_ATA`; `examples/sealed` `CloseTokenAccount` (12) | The close as the deployed program takes it, `[owner (s), eata (w), recipient (w)]`, for an empty eata: in LiteSVM against the real program (`espl_deployed.rs`: the official layout refused, a balance refused, the custodian's by CPI) and on the local private rollup (`spike-espl`). The official `CloseEphemeralAta` (fields `payer, eata, user`) is no longer re-exported | Broker: delete `close_eata` in `programs/broker/src/sealed.rs` and call `spl::CloseEphemeralAta { owner: custodian.account, eata, recipient }.invoke_signed(&[Signer::from(&custodian.seeds())])`; delete `closeEphemeralAta` in `clients/broker/src/private.ts` and import it from `rollup-kit-web` (same arguments `{ owner, mint, recipient }`); its `runtime_sealed.rs` constant `CLOSE` can use `spl::EphemeralSplDiscriminator::CloseEphemeralAta` as now. A product that named the official `spl::CloseEphemeralAta` (none does) moves to the new fields |
| `rollup-kit-test` `Env::load_espl_programs`, `magicblock_so`; `examples/sealed/tests/espl_deployed.rs` (new) | The eSPL finding as a test anyone can re-run against a new build (`ESPL_SO`, `DLP_SO`, `PERMISSION_SO`), and the rule "Anyone can freeze anyone's ephemeral token account" | Broker (`programs/broker/tests/runtime_espl.rs`): delete `espl_so()` and the `add_program(ESPL, so)` lines, call `world.env.load_espl_programs()` (it also loads the permission program, which `CreateEphemeralAtaPermission` calls). Every product with eatas: deposit and delegate in one transaction, withdraw as soon as an undelegation lands |
| `scripts/lib.mjs` `fetchTx` (now exported) | Asks for transactions up to version 1, then 0 if the RPC refuses that: MagicBlock's committor sends version 1 transactions on Solana, which an RPC asked for 0 refuses ("Transaction version (1) is not supported by the requesting client"), so `send` lost their fee and logs. `spike-counter` reads the committor's transaction (version 1) and shows the refusal with 0; the rollup's own port takes the version 1 ask (`spike-espl` reads a refusal's logs there) | Chit (`scripts/local-e2e.mjs`): its own `maxSupportedTransactionVersion: 1` reads may use `fetchTx(rpc, signature)`. Nothing is required |
| `feed-kit::status::router(status, last_landed, max_silence_s)` | The maximum silence of `/healthz` is the service's: the fixed 30 s flapped for a reporter that posts every 60 s when nothing moves (Depthmark). `MAX_SILENCE_S` is gone; `healthy` takes the silence too | Buffer (`services/bufferd/src/service.rs`, `status::router(..)`): add a third argument, 30 keeps today's behaviour (its reporter posts at least every 4 s). Chit (`services/chitd/src/main.rs`, `feed_kit::status::router(..)`): add a third argument of at least twice `POST_WHEN_AGE_S` (default 120, so 240): with 30 its `/healthz` fails whenever the price holds still for 30 s. Depthmark (`services/depthmarkd/src/http.rs` `router`): delete its own `/status` and `/healthz` and build `feed_kit::status::router(status_json, last_landed, max_silence_s).nest("/v1", routes(app))` |
| `feed-kit::client::Client::named` (new) | Failures name the API the client talks to (`"Jupiter quote: HTTP 400"`); "CoinGecko" stays the default | Depthmark (`services/depthmarkd/src/jupiter.rs`): `Client::new(plan, budget)?.named("Jupiter")`, and drop the `"Jupiter: "` its `map_err` adds |
| `feed-kit::rpc::{door_login, door_rpc}` (new), `Rpc::url` | The private rollup's front door from Rust: the challenge signed with the wallet's key, the token in the URL. Mock-door tests check the signature; `LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh -- cargo test -p feed-kit --test door -- --ignored` logged in to MagicBlock's door and read through it (11 Dec 2026) | Broker (`agent/src/net.rs`): delete `door_login` and `door_rpc` and import them from `feed_kit::rpc` (same signatures) |
| `rollup-kit-web` `sendWithWallet`, `confirmSignature`, `SendingWallet`, `METHOD_NOT_FOUND`, `mobileWalletSender` (new); `MobileWallet.signAndSendTransactions` (optional) | Mobile Wallet Adapter 2.0 makes sign-and-send the required method and signing alone optional: a sending wallet signs and sends from the slot the blockhash was read at, and the client waits for the signature it got back; a wallet answering "method not found" signs only through `signOnly`. Tested with mocks; no device | Chit (`mobile/core/wallet.ts`): delete `confirmed`, `sendWithWallet`, `METHOD_NOT_FOUND` and `SignAndSendTransactions`; pass the wallet as a `SendingWallet`, `{ address, signAndSendTransaction: async (bytes, { minContextSlot }) => signAndSend(getTransactionDecoder().decode(bytes), minContextSlot) }`, to the kit's `sendWithWallet(rpc, wallet, instructions, { ...options, signOnly })`, and use `confirmSignature` where it waited itself (the same 250 ms polls and 60 s limit) |
| `examples/counter`, `examples/sealed`, `scripts/spike-counter.mjs`, `scripts/spike-cranks.mjs` | The counter's board is `["board", nonce]`, its nonce in `Sponsor.board_nonce` (the sponsor is 32 bytes); `InitBoard` takes the nonce, `PostReference` and `Bump` take the sponsor. The sealed `Schedule` takes a nonce first; its crank seed ends with it. `scripts/spike-squat.mjs` is new (Spike 4) | Nothing: examples |
| `scripts/local-rollup.sh` (exit codes, lock) | The free-space guard exits **73** (it exited 1, as a failed check does); a validator or helper that does not come up exits **70** (was 1). Callers now take the lock **in the order they came**: each queues a ticket (arrival time, pid, the pid's start time) in `<lock>.queue`, only the first live ticket tries the lock, and a dead caller's ticket is dropped (flock alone let a caller wait 1,069 s behind three later ones, Buffer). The waiting line says how many wait ahead. `<lock>.who` is removed when the run ends, so it names a holder only while there is one | Treat 73 as "not enough disk to start" and 70 as "the stack did not start", like 74 and 75: not a failed check. Nothing else changes |

## How Solana is used

A program built on the kit keeps three kinds of account. Mainnet-only accounts hold configuration and outcomes. Delegated accounts are created on mainnet, handed to the delegation program in the same instruction, and written in the rollup; their state returns to mainnet only when the program schedules a commit. Ephemeral accounts exist only in the rollup. Sessions let a wallet sign once on mainnet and then act in the rollup without prompts, for the actions the program names.

## How CoinGecko API is used

`feed-kit` is the only code that talks to CoinGecko. It reads prices and market data over REST with the plan's key in a header, inside a per-minute and monthly call budget, and turns a reading into a reference value that a reporter posts into a rollup account.

CoinGecko's terms forbid keeping API data beyond a 24 hour cache. The kit is built around that: responses live in memory only (`cache` cannot hold anything longer than 24 hours and nothing is written to disk), reference values belong in ephemeral rollup accounts, which are overwritten each tick and cannot be committed, and mainnet state should hold only what the product itself decided. A reporter that loses its source stops posting instead of restamping old data. Products show "Powered by CoinGecko" wherever the data appears.

Test fixtures follow the 24 hour rule too, because a committed file outlives any cache. Each `*.sample.json` in `crates/feed-kit/tests/fixtures` is written by hand: the shape of a real response with invented values, such as the id `sample-major` and images on `example.invalid`. `onchain-without-key-401-2026-12-09.json` stands for the 401 error the keyless API gave an `/onchain/...` path on 9 Dec 2026 and holds no market data. Among the tests, only the ignored ones in `crates/feed-kit/tests/live.rs` call the API. They decode the responses as they arrive and write nothing: 8 of the 9 need a key and one calls the keyless API.

## Layout

```
crates/rollup-kit/        src/{lib,account,reader,magicblock,session,reference,per}.rs  tests/encodings.rs
crates/rollup-kit-test/   src/lib.rs  mocks/{magic,dlp}  fixtures/*.so
crates/feed-kit/          src/{plan,client,budget,cache,reference,reporter,status,solana,rpc,topup}.rs  tests/
ts/                       src/{execute,accounts,instructions,nonce,session,signers,errors,spl,espl,relay}.ts  test/  fixtures/kit.json
examples/counter/         src/lib.rs  tests/{common,runtime_local,runtime_rollup,abi_fixtures}
examples/sealed/          src/lib.rs  tests/runtime.rs
scripts/                  lib.mjs  local-rollup.sh  spike-counter.mjs  spike-sealed.mjs  spike-cranks.mjs  spike-espl.mjs  spike-squat.mjs  secret-scan.sh  build-mocks.sh
toolchain/runtime.env     .github/workflows/ci.yml  .env.example
```

## The rollup spikes

### Spike 1: the counter on a real rollup (passes locally)

`AUTHORITY` is the upgrade authority, which `Init` requires.

```sh
ID=$(solana-keygen pubkey <a throwaway keypair>)
AUTHORITY=<another throwaway keypair file>
COUNTER_PROGRAM_ID=$ID cargo build-sbf --manifest-path examples/counter/Cargo.toml --features bpf-entrypoint --sbf-out-dir <dir>
scripts/local-rollup.sh "$ID=<dir>/counter.so@$AUTHORITY" -- \
  node scripts/spike-counter.mjs --program "$ID" --l1 localnet --er er-local --authority "$AUTHORITY" --send
```

`local-rollup.sh` starts a local Solana validator and a local MagicBlock rollup, runs the command and removes both, then says whether anything is left running (it should say "nothing left running"). One run at a time: other callers wait on a lock outside every repository and take it in the order they came. On 11 Dec 2026 all 21 checks passed, the first being that only the upgrade authority can `Init`. What the run showed:

| Fact | Measured locally |
| --- | --- |
| `Init` and `Open` delegate on create | the mainnet copies belong to the delegation program straight after; the rollup shows the counter as the program's on first read |
| Ephemeral rent | exactly `(48 + 60) * 32 = 3456` lamports from the sponsor, returned in full on close; the board never exists on mainnet |
| Rollup writes stay in the rollup | the mainnet copy is unchanged until a commit |
| **A fee payer holding only its rent cannot commit** | `Settle` is refused with `InsufficientFundsForRent` and changes nothing. A program's delegated payer must be topped up before its first commit: `topUp` in the script, `feed_kit::topup` in a service |
| Top-up of a delegated account from mainnet | in the rollup about 0.4 s after the mainnet transaction |
| One commit intent for two accounts | `Checkpoint` committed the counter and the sponsor (the fee payer itself) in one intent (`commit_two`, indices 3 and 0); both reached mainnet about 0.4 s later |
| Commit with a post-commit action | commit on mainnet about 0.4 s after the rollup transaction, the action in the same moment, run exactly once; 6,000 lamports from the sponsor |
| Commit and undelegate | the program owns the account on mainnet again after about 0.6 s; `Close` then succeeds |

Local set-up the script does for itself and devnet does not need: it funds the ephemeral SPL program's shared rent pool, which a fresh validator starts empty.

**Disk.** The rollup writes two 4 GiB ledger files in full before it starts (8.1 GB with AccountsDB), whatever the superblock length or `[engine.ledger] size-limit`; a preload that turns `fallocate` into a sparse extend does not help, because the rollup process carried and mapped it and both files were still fully allocated (the shim itself worked on `fallocate(1)`: 64 MiB apparent, 0 on disk). The local Solana validator's ledger then grows by its RocksDB write-ahead log: 108 MB a minute, measured over 150 s on 11 Dec 2026, the same with `--limit-ledger-size 10000` (a cap on shreds, not on that log); Buffer measured about 170 MB a minute over a 33-minute run once memtables flush. So the launcher asks for 8.1 GB plus 0.17 GB for each minute of `LOCAL_ROLLUP_MINUTES` (default 2) plus a floor (`LOCAL_ROLLUP_FLOOR_MB`, default 300), and a watchdog stops the run, exit 74, if free space falls under the floor: a full disk kills the rollup (`StorageFull`) and every build on the machine.

[Devnet evidence](docs/devnet/README.md) covers the normal run and an interrupted action. The fee beyond the sponsored allowance remains unmeasured.

### Spike 2: the sealed account (the deciding half passes locally)

```sh
SEALED_PROGRAM_ID=$ID cargo build-sbf --manifest-path examples/sealed/Cargo.toml --features bpf-entrypoint --sbf-out-dir <dir>
LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh "$ID=<dir>/sealed.so" -- node scripts/spike-sealed.mjs --program "$ID" --send
```

`LOCAL_ROLLUP_PRIVATE=1` adds MagicBlock's query filtering service (0.1.3) on port 6699: the token-gated front door a private rollup is read through. On 9 Dec 2026 all 14 checks passed against `examples/sealed` (`Init`, `Seal`, `PlaceBid`):

| Question | Measured locally |
| --- | --- |
| Can a program seal an account with an empty member list? | Yes: `acl::seal` signed by the account's own seeds creates a 68-byte permission that exists only in the rollup |
| Who can read the sealed account through the door? | Nobody: an outsider with a token, the wallet that paid for the seal, and a caller with no token are all answered as if the account did not exist |
| Can a wallet that cannot read it still change it? | Yes: an outsider's `PlaceBid` updated the book |
| Can the bid be read from the transaction instead? | No: `getTransaction` answers every caller, the bidder included, with no instructions, account keys, logs or balances; `getSignaturesForAddress` of the book returns nothing |
| Does anything reach mainnet? | No, without a commit |

Three things a product must design around:

* **Before `Seal` the account is public**, to callers with no token too. Seal in the instruction that makes the account usable, and refuse bids until then.
* **A wallet's own list of rollup signatures is visible to others** (`getSignaturesForAddress` of the bidder returned its signatures). The contents are hidden, but that a wallet sent something, and when, is not. If who bid must stay secret, have every member send a transaction each round.
* **The bidder cannot read their bid back** from the chain, so the app has to remember it.

What this run cannot show: that the operator cannot read the account. Locally the rollup's own port is open, and the script uses it to check results; on MagicBlock's private rollup that port is inside a TEE, which only the devnet TEE endpoint can demonstrate. Since run elsewhere: a VRF callback on Solana (Chit, see Spike 2b) and ephemeral token accounts into the rollup and back (Spike 3). If the devnet TEE run contradicts the table, the fallback is a hash commit and reveal on an ordinary rollup, which needs nothing from the `per` feature.

### Spike 2b: a crank, and who can pay for randomness (passes locally)

```sh
LOCAL_ROLLUP_CRANKER=1 LOCAL_ROLLUP_VRF=both scripts/local-rollup.sh "$ID=<dir>/sealed.so" -- \
  node scripts/spike-cranks.mjs --program "$ID" --send
```

`LOCAL_ROLLUP_CRANKER=1` starts Hydra's crank runner against the rollup (a throwaway key, funded and delegated by the runner itself); `LOCAL_ROLLUP_VRF=base`, `er` or `both` starts MagicBlock's VRF oracle against the Solana validator, the rollup, or both. That oracle answers only its own queues (`GKE6d7iv…`, the official crate's `DEFAULT_TEST_QUEUE`, and `Sc9MJ…`), never the default queue `Cuj97gg…`. On 11 Dec 2026 all 16 checks passed:

| Question | Measured locally |
| --- | --- |
| Does a scheduled crank fire with nobody sending anything? | Yes: `Schedule` in rollup slot 60 with 5 runs every 20 slots, and `Tick` ran in slots 81, 101, 121, 141 and 161, each one slot after it was due (5 s in all), then stopped (11 Dec 2026). The 10 Dec reading, "`Tick` ran 5 times within about a second", was wrong: the kit then sent start slot 0, Hydra ran the crank once a slot to catch up from slot 0, and the run used up its 5 runs in the burst |
| Can a wallet send the cranked instruction itself? | No: `require_hydra_crank` refuses it |
| What happens to a crank after its runs? | It stays (223 bytes, still Hydra's, 5 s later) until cancelled: `Cancel` closed it and refunded its 9,056 lamports, `(223 + 60) * 32`, to the book |
| Can a program cancel a running crank? | Yes, when its authority is a delegated account of the program (here the book, signing with its seeds): a forever crank on the same seed ran, `Cancel` closed it, refunded exactly 9,056 lamports, and no run followed in the next four intervals. A wallet authority cannot: the refund to a wallet is refused in the rollup (`InvalidAccountForFee`, Depthmark) |
| What does Hydra do with a run that fails? | Retries it within the next slots (failing triggers never land) and parks the crank after 10 failures in a row, about 13 s; nothing un-parked one (Buffer, Depthmark). See the quiet form under "Rules that are easy to get wrong" |
| Can a wallet forge the VRF callback? | No: only the VRF program's identity for this program is accepted |
| Can a wallet pay for a randomness request inside the rollup? | **No.** The VRF program's fee transfer from the wallet fails with "Account is immutable": accounts the rollup does not own are read-only there. Ask for randomness on Solana before delegating (as Chit does), or pay from a delegated PDA |

The crank account is owned by Hydra's ephemeral program (`eHyd5…`), at `["crank", payer, seed]`, and its size depends on the instruction it schedules: 120 bytes of header plus the instruction (2 + 33 a meta + 32 + 2 + its data). The sealed example's `Tick` over two accounts makes 223 bytes; Chit's tick over eight accounts, 421; Buffer's sample, 225; Depthmark's level crank over one board page, 289. Its ephemeral rent is `(len + 60) * 32`.

A VRF callback has run on Solana with the local oracle: Chit asked on the test queue (`GKE6d7iv…`, through its local-only `local-vrf` build) and the callback drew the order 406 to 407 ms after the request (10 Dec 2026). A callback inside the rollup, and a draw on the default queue, which only MagicBlock's oracle serves, have not run.

### Spike 3: ephemeral token accounts (passes locally)

```sh
LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh "$ID=<dir>/sealed.so" -- node scripts/spike-espl.mjs --program "$ID" --send
```

Tokens go into the rollup and back two ways at once: a wallet through `rollup-kit-web`'s `espl` builders, and `examples/sealed`'s custodian (a PDA of the program that is never created or delegated) through `per::spl` by CPI. On 11 Dec 2026 all 14 checks passed:

| Question | Measured locally |
| --- | --- |
| What do the deployed accounts look like? | The vault for a mint is 65 bytes (mint, its token account, which is the vault PDA's associated one, bump); an eata is 80 bytes (owner, mint, amount at byte 64, bump at byte 72, padding). The official crate says 32 and 72 |
| Do deposits and delegation work through the kit? | Yes: 300 and 200 deposited, both eatas delegated (the custodian's by CPI with the payer writable) |
| Where does a delegated balance show in the rollup? | At the owner's associated token account, 75 ms after delegation, and an ordinary token transfer through the door moved 120 between them (fee 0); Solana's eatas were unchanged |
| Who can bring it back? | Only the owner: Alice undelegating the custodian's eata was refused (`InvalidSeeds`; the door gave no logs, `send` read them on the rollup's own port); the custodian (by CPI) and Alice each undelegated their own, and Solana's eatas held 320 and 180 about 0.4 s later |
| Does the withdrawal work? | With the owner first, yes, for both; with the owner sixth (the official Rust builder's order) it is refused (`MissingRequiredSignature`). All 1,000 tokens accounted for at the end |

Broker's runs (10 Dec) add what this spike does not repeat: the official `DelegateEphemeralAta` (payer read-only) fails inside a program with "writable privilege escalated", and an owner the rollup holds as delegated cannot undelegate its eata (the Magic program wants a fee vault the token program does not pass).

### Spike 4: addresses a stranger can block, and the nonce (passes locally)

```sh
LOCAL_ROLLUP_CRANKER=1 scripts/local-rollup.sh "$COUNTER=<dir>/counter.so@$AUTHORITY" "$SEALED=<dir>/sealed.so" -- \
  node scripts/spike-squat.mjs --counter "$COUNTER" --sealed "$SEALED" --authority "$AUTHORITY" --send
```

A stranger with no role sends 1,000,000 lamports on Solana to an address before the rollup creates an account there. On 11 Dec 2026:

| Question | Measured locally |
| --- | --- |
| What does the rollup then show at that address? | A system account holding the stranger's lamports, no data |
| Can the rollup still create there? (bcf32fb, the examples' fixed addresses; 8 of 8) | No. The counter's `InitBoard` at `["board"]`: "Program Magic111... failed: invalid account data for instruction". The sealed crank (`["crank", book, seed]`): "Program eHyd5... failed: invalid account data for instruction". The delegated book's permission: "Program ACLseo... failed: invalid account data for instruction" |
| With a nonce? (HEAD; 13 of 13) | The stranger funded the address of one nonce: `InitBoard` and `Schedule` there are refused with `AddressTaken` (0x6b0a) before the Magic program or Hydra is called, and nothing changes; `withFreshNonce` takes the next nonce and both are made; the sponsor keeps the board's nonce and the book the crank's address |
| Does funding the address after the account exists matter? | No: the board (0 lamports and 48 bytes in the rollup) took a post, and the crank (223 bytes) ran all 4 of its runs after the stranger funded their addresses |
| A delegated account's permission? | Still blocked: the address follows from the book, which is public on Solana. Refused with `AddressTaken` |


### Long Tail builds

The four companion apps pin this public repository in CI. Clone it as `rollup-kit` beside the product directory. Each app lists its tested revision. [Devnet checks](docs/devnet/README.md) cover the example counter, private book and test token accounts. A successful example alone cannot establish the safety of private custody.

### Private CI

Buffer, Broker, Depthmark and Chit each use a separate read-only deploy key for this repository. Each application pins its checkout in its own workflow. Rotate the matching key and its repository secret `ROLLUP_KIT_SSH_KEY` together.
