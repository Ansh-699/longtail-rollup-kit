//! LiteSVM harness for a program built on rollup-kit, lifted from the
//! generic part of Equinox v2's `tests/common/mod.rs`.
//!
//! The harness loads the built `.so`, so tests run the real SBF program.
//! Three ways to run it:
//!
//! * **local mode** (the program's validator is all zeros): no MagicBlock
//!   call is made, so every instruction runs with nothing else loaded.
//! * **the real delegation program** ([`Env::load_delegation_program`]),
//!   when its binary is at hand: delegate-on-create runs against it.
//! * **mocks** ([`Env::load_mock_delegation_program`],
//!   [`Env::load_mock_magic_program`]): stand-ins that let the commit,
//!   ephemeral-account and undelegate-callback code paths execute. They
//!   prove the CPIs are well formed, not what a rollup does with them.
//!
//! LiteSVM is one ledger, so the test plays both layers:
//! [`Env::enter_rollup`] shows delegated accounts the way the rollup does
//! (owned by the program), [`Env::leave_rollup`] the way mainnet does
//! (owned by the delegation program).

use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
pub use litesvm::{self, types::TransactionMetadata, LiteSVM};
use magic::args::{BaseActionArgs, CommitTypeArgs, MagicIntentBundleArgs, UndelegateTypeArgs};
pub use magic::instruction::MagicBlockInstruction;
pub use magicblock_magic_program_api as magic;
use rollup_kit::{account::Layout, magicblock, pinocchio::error::ProgramError};
use solana_account::Account;
pub use solana_address::Address;
use solana_clock::Clock;
pub use solana_instruction::{account_meta::AccountMeta, Instruction};
pub use solana_keypair::Keypair;
use solana_message::Message;
use solana_program_pack::Pack;
pub use solana_signer::Signer;
use solana_transaction::Transaction;
pub use spl_token_interface;
use spl_token_interface::{
    instruction as token_ix,
    state::{Account as TokenAccount, Mint},
};

pub const SYSTEM: Address = Address::new_from_array([0; 32]);
pub const TOKEN_PROGRAM: Address = spl_token_interface::ID;
/// `ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL`.
pub const ATA_PROGRAM: Address = Address::new_from_array([
    140, 151, 37, 143, 78, 36, 137, 241, 187, 61, 16, 41, 20, 142, 13, 131, 11, 90, 19, 153, 218,
    255, 16, 132, 4, 142, 123, 216, 219, 233, 248, 89,
]);
pub const DELEGATION_PROGRAM: Address = magicblock::DELEGATION_PROGRAM_ID;
pub const MAGIC_PROGRAM: Address = magicblock::MAGIC_PROGRAM_ID;
pub const MAGIC_CONTEXT: Address = magicblock::MAGIC_CONTEXT_ID;
pub const MAGIC_VAULT: Address = magicblock::EPHEMERAL_VAULT_ID;
/// `SPLxh1LVZzEkX99H6rqYizhytLWPZVV296zyYDPagv2`, MagicBlock's ephemeral SPL token program.
pub const ESPL_PROGRAM: Address = Address::new_from_array([
    6, 128, 200, 234, 115, 202, 172, 225, 29, 240, 193, 184, 192, 229, 47, 173, 17, 234, 44, 108,
    0, 194, 128, 125, 224, 239, 6, 229, 135, 199, 95, 71,
]);
/// `ACLseoPoyC3cBqoUtkbjZ4aDrkurZW86v19pXz2XQnp1`, MagicBlock's permission program.
pub const PERMISSION_PROGRAM: Address = Address::new_from_array([
    136, 161, 10, 196, 33, 152, 1, 214, 246, 106, 29, 60, 6, 152, 192, 102, 169, 175, 212, 217,
    180, 252, 231, 71, 151, 141, 209, 5, 168, 212, 103, 82,
]);
/// The clock every `Env` starts at.
pub const START: i64 = 1_000_000;

const MOCK_MAGIC_SO: &[u8] = include_bytes!("../fixtures/mock_magic.so");
const MOCK_DLP_SO: &[u8] = include_bytes!("../fixtures/mock_dlp.so");
/// rollup-kit's own `target/deploy`: a `dlp.so` dropped there serves every
/// repository that depends on the kit by path.
const KIT_DEPLOY_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/deploy");

/// `$SBF_OUT_DIR/<name>.so` when the variable is set, else
/// `<default_dir>/<name>.so`.
pub fn so_path(default_dir: impl AsRef<Path>, name: &str) -> PathBuf {
    std::env::var_os("SBF_OUT_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_dir.as_ref().to_path_buf())
        .join(format!("{name}.so"))
}

/// The built program `<name>.so`: in `$SBF_OUT_DIR`, else in `target/deploy`
/// two directories above the calling crate (`programs/<name>` or
/// `examples/<name>` of a repository that builds with
/// `--sbf-out-dir target/deploy`).
#[macro_export]
macro_rules! program_so {
    ($name:expr) => {
        $crate::so_path(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/deploy"),
            $name,
        )
    };
}

/// The package of MagicBlock's local validators, which ships the programs a
/// local base validator starts with, and the delegation program's file in it.
const VALIDATOR_PACKAGE: &str = "@magicblock-labs/ephemeral-validator";
const DLP_DUMP: &str = "DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh.so";

/// The real delegation program binary. First hit of:
///
/// 1. `$DLP_SO`;
/// 2. `dlp.so` in `default_dir` (the calling repository's `target/deploy`);
/// 3. `dlp.so` in rollup-kit's `target/deploy`;
/// 4. the copy inside the globally installed
///    `@magicblock-labs/ephemeral-validator` npm package
///    (`~/.npm-global/lib/node_modules`, then `npm root -g`).
///
/// It is too large to commit. `npm i -g @magicblock-labs/ephemeral-validator`
/// brings it, and with network access so does `solana program dump
/// DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh target/deploy/dlp.so --url
/// devnet`.
pub fn dlp_so(default_dir: impl AsRef<Path>) -> Option<PathBuf> {
    locate_dlp(
        std::env::var_os("DLP_SO").map(PathBuf::from),
        &[
            default_dir.as_ref().join("dlp.so"),
            Path::new(KIT_DEPLOY_DIR).join("dlp.so"),
        ],
    )
    .or_else(npm_dlp_so)
}

/// Steps 1 to 3 of [`dlp_so`]: the first of `from_env` (unless empty) and
/// `candidates` that exists.
fn locate_dlp(from_env: Option<PathBuf>, candidates: &[PathBuf]) -> Option<PathBuf> {
    from_env
        .filter(|path| !path.as_os_str().is_empty())
        .into_iter()
        .chain(candidates.iter().cloned())
        .find(|path| path.exists())
}

/// The delegation program inside the validator package under `node_modules`
/// (a global `node_modules` directory), wherever the package keeps it.
pub fn dlp_in_node_modules(node_modules: impl AsRef<Path>) -> Option<PathBuf> {
    find_file(&node_modules.as_ref().join(VALIDATOR_PACKAGE), DLP_DUMP, 4)
}

fn find_file(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let here = dir.join(name);
    if here.is_file() {
        return Some(here);
    }
    // The package's own dependencies are not searched.
    let mut below: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| depth > 0 && path.is_dir() && !path.ends_with("node_modules"))
        .collect();
    below.sort();
    below.iter().find_map(|dir| find_file(dir, name, depth - 1))
}

/// Step 4 of [`dlp_so`], looked up once a process: `npm root -g` starts npm.
fn npm_dlp_so() -> Option<PathBuf> {
    static FOUND: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOUND
        .get_or_init(|| {
            let home = std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".npm-global/lib/node_modules"));
            home.and_then(dlp_in_node_modules).or_else(|| {
                let npm = std::process::Command::new("npm")
                    .args(["root", "-g"])
                    .output()
                    .ok()?;
                dlp_in_node_modules(String::from_utf8(npm.stdout).ok()?.trim())
            })
        })
        .clone()
}

/// MagicBlock's ephemeral SPL token program in the validator package.
pub const ESPL_DUMP: &str = "SPLxh1LVZzEkX99H6rqYizhytLWPZVV296zyYDPagv2.so";
/// MagicBlock's permission program in the validator package.
pub const PERMISSION_DUMP: &str = "ACLseoPoyC3cBqoUtkbjZ4aDrkurZW86v19pXz2XQnp1.so";

/// Another of MagicBlock's programs: `$<var>` when it names a file, else
/// `file` beside the delegation program in the validator package (its
/// `bin/local-dumps`, 2.0.3 here). A build dumped from a cluster (`solana
/// program dump <id> <file>`) is tested by naming it in the variable.
pub fn magicblock_so(var: &str, file: &str) -> Option<PathBuf> {
    locate_dlp(std::env::var_os(var).map(PathBuf::from), &[])
        .or_else(|| Some(npm_dlp_so()?.with_file_name(file)).filter(|path| path.is_file()))
}

/// True when `REQUIRE_REAL_DLP` is set to anything but `0` or nothing: a
/// test run that must not pass without the real delegation program.
pub fn require_real_dlp() -> bool {
    std::env::var_os("REQUIRE_REAL_DLP").is_some_and(|value| !value.is_empty() && value != "0")
}

pub fn w(address: Address) -> AccountMeta {
    AccountMeta::new(address, false)
}
pub fn r(address: Address) -> AccountMeta {
    AccountMeta::new_readonly(address, false)
}
pub fn ws(address: Address) -> AccountMeta {
    AccountMeta::new(address, true)
}
pub fn rs(address: Address) -> AccountMeta {
    AccountMeta::new_readonly(address, true)
}

/// Reads a `Layout` account from raw bytes (unaligned).
pub fn read<T: Layout>(data: &[u8]) -> T {
    assert!(data.len() >= size_of::<T>(), "account too short");
    unsafe { std::ptr::read_unaligned(data.as_ptr() as *const T) }
}

/// The error as it appears in a failed transaction's debug text:
/// `Custom(<code>)` for a program's own error, the variant name for a
/// built-in `ProgramError`.
pub fn code(error: impl Into<ProgramError>) -> String {
    match error.into() {
        ProgramError::Custom(code) => format!("Custom({code})"),
        other => format!("{other:?}"),
    }
}

/// Fails unless `result` is a refusal with exactly `error`.
#[track_caller]
pub fn assert_err(result: Result<TransactionMetadata, String>, error: impl Into<ProgramError>) {
    let expected = code(error);
    match result {
        Ok(_) => panic!("expected {expected}, got success"),
        Err(text) => {
            // `send` formats failures as `<error> | <logs>`.
            let failure = text.split(" | ").next().unwrap_or_default();
            assert!(
                failure.contains(&expected),
                "expected {expected}, got {text}"
            );
        }
    }
}

/// The accounts a creating instruction appends to delegate `account` of
/// `program_id`: `[buffer (w), record (w), metadata (w), delegation_program,
/// program]`.
pub fn delegation_tail(program_id: &Address, account: &Address) -> Vec<AccountMeta> {
    let dlp =
        |tag: &[u8]| Address::find_program_address(&[tag, account.as_ref()], &DELEGATION_PROGRAM).0;
    let buffer = Address::find_program_address(
        &[magicblock::DELEGATE_BUFFER_TAG, account.as_ref()],
        program_id,
    )
    .0;
    vec![
        w(buffer),
        w(dlp(magicblock::DELEGATION_RECORD_TAG)),
        w(dlp(magicblock::DELEGATION_METADATA_TAG)),
        r(DELEGATION_PROGRAM),
        r(*program_id),
    ]
}

/// The accounts a committing instruction appends: `[magic_context (w),
/// fee_vault (w), magic_program]`.
pub fn commit_tail(validator: &[u8; 32]) -> Vec<AccountMeta> {
    vec![
        w(MAGIC_CONTEXT),
        w(magicblock::fee_vault_address(validator)),
        r(MAGIC_PROGRAM),
    ]
}

/// One account as the mock Magic program saw it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallAccount {
    pub address: Address,
    pub owner: Address,
    pub is_signer: bool,
    pub is_writable: bool,
}

/// One CPI the mock Magic program received.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MagicCall {
    pub data: Vec<u8>,
    pub accounts: Vec<CallAccount>,
}

impl MagicCall {
    /// The call as the official crate decodes it. Panics on bytes the Magic
    /// program could not have decoded either.
    pub fn instruction(&self) -> MagicBlockInstruction {
        bincode::deserialize(&self.data).expect("not a MagicBlockInstruction")
    }

    /// The intent bundle of a `ScheduleIntentBundle` call.
    pub fn bundle(&self) -> MagicIntentBundleArgs {
        match self.instruction() {
            MagicBlockInstruction::ScheduleIntentBundle(bundle) => bundle,
            other => panic!("not a ScheduleIntentBundle: {other:?}"),
        }
    }

    fn resolve(&self, indices: &[u8]) -> Vec<Address> {
        indices
            .iter()
            .map(|&index| self.accounts[index as usize].address)
            .collect()
    }

    /// Accounts the bundle commits and keeps delegated.
    pub fn committed(&self) -> Vec<Address> {
        let bundle = self.bundle();
        let kept = [&bundle.commit, &bundle.commit_finalize];
        kept.into_iter()
            .flatten()
            .flat_map(|commit| self.resolve(commit.committed_accounts_indices()))
            .collect()
    }

    /// Accounts the bundle commits and hands back to their program.
    pub fn undelegated(&self) -> Vec<Address> {
        let bundle = self.bundle();
        let released = [
            &bundle.commit_and_undelegate,
            &bundle.commit_finalize_and_undelegate,
        ];
        released
            .into_iter()
            .flatten()
            .flat_map(|args| self.resolve(args.committed_accounts_indices()))
            .collect()
    }

    /// The bundle's post-commit actions as mainnet instructions, in order,
    /// exactly as scheduled: no account signs.
    pub fn actions(&self) -> Vec<Instruction> {
        let bundle = self.bundle();
        let of_commit = |commit: &CommitTypeArgs| match commit {
            CommitTypeArgs::WithBaseActions { base_actions, .. } => base_actions.clone(),
            CommitTypeArgs::Standalone(_) => vec![],
        };
        let mut actions: Vec<BaseActionArgs> = vec![];
        for commit in [&bundle.commit, &bundle.commit_finalize]
            .into_iter()
            .flatten()
        {
            actions.extend(of_commit(commit));
        }
        let released = [
            &bundle.commit_and_undelegate,
            &bundle.commit_finalize_and_undelegate,
        ];
        for args in released.into_iter().flatten() {
            actions.extend(of_commit(&args.commit_type));
            if let UndelegateTypeArgs::WithBaseActions { base_actions } = &args.undelegate_type {
                actions.extend(base_actions.clone());
            }
        }
        actions.extend(bundle.standalone_actions.clone());
        actions
            .into_iter()
            .map(|action| Instruction {
                program_id: Address::new_from_array(action.destination_program.to_bytes()),
                accounts: action
                    .accounts
                    .iter()
                    .map(|meta| AccountMeta {
                        pubkey: Address::new_from_array(meta.pubkey.to_bytes()),
                        is_signer: false,
                        is_writable: meta.is_writable,
                    })
                    .collect(),
                data: action.args.data,
            })
            .collect()
    }
}

/// Every CPI the mock Magic program received in a transaction, in order.
pub fn magic_calls(meta: &TransactionMetadata) -> Vec<MagicCall> {
    recorded_calls(meta, &MAGIC_PROGRAM)
}

/// Every call the recorder loaded at `program` received in a transaction
/// (see [`Env::load_recorder`]), in order.
pub fn recorded_calls(meta: &TransactionMetadata, program: &Address) -> Vec<MagicCall> {
    let magic = program.to_string();
    let mut stack: Vec<&str> = vec![];
    let mut calls = vec![];
    for line in &meta.logs {
        let Some(rest) = line.strip_prefix("Program ") else {
            continue;
        };
        if let Some(fields) = rest.strip_prefix("data: ") {
            if stack.last() != Some(&magic.as_str()) {
                continue;
            }
            let mut fields = fields
                .split(' ')
                .map(|field| BASE64.decode(field).expect("base64 log field"));
            let data = fields.next().expect("instruction data");
            let records = fields.next().unwrap_or_default();
            let accounts = records
                .as_chunks::<66>()
                .0
                .iter()
                .map(|record| CallAccount {
                    address: Address::new_from_array(record[..32].try_into().unwrap()),
                    owner: Address::new_from_array(record[32..64].try_into().unwrap()),
                    is_signer: record[64] == 1,
                    is_writable: record[65] == 1,
                })
                .collect();
            calls.push(MagicCall { data, accounts });
        } else if let Some((program, _)) = rest.split_once(" invoke [") {
            stack.push(program);
        } else if rest.ends_with(" success") || rest.contains(" failed") {
            stack.pop();
        }
    }
    calls
}

pub struct Env {
    pub svm: LiteSVM,
    pub program_id: Address,
    /// Funded with 1,000 SOL. The mint authority of [`Env::create_mint`],
    /// and the fee payer of [`Env::send_payer`].
    pub payer: Keypair,
    pub now: i64,
    /// Every instruction sent to the program under test, for client
    /// fixtures.
    pub sent: Vec<Instruction>,
    so_dir: PathBuf,
}

impl Env {
    /// Loads the built program at `so` as `program_id` and sets the clock to
    /// [`START`]. Use [`program_so!`] for the path.
    pub fn new(program_id: Address, so: impl AsRef<Path>) -> Self {
        let so = so.as_ref();
        let bytes = std::fs::read(so).unwrap_or_else(|error| {
            panic!(
                "cannot read {}: {error}. Build it first: cargo build-sbf --manifest-path \
                 <program>/Cargo.toml --features bpf-entrypoint --sbf-out-dir target/deploy",
                so.display()
            )
        });
        let so_dir = so.parent().map(Path::to_path_buf).unwrap_or_default();
        Self::from_bytes(program_id, &bytes, so_dir)
    }

    fn from_bytes(program_id: Address, program: &[u8], so_dir: PathBuf) -> Self {
        let mut svm = LiteSVM::new();
        svm.add_program(program_id, program)
            .expect("load the program under test");
        let payer = Keypair::new_from_array([1; 32]);
        svm.airdrop(&payer.pubkey(), 1_000_000_000_000).unwrap();
        let mut env = Self {
            svm,
            program_id,
            payer,
            now: START,
            sent: vec![],
            so_dir,
        };
        env.set_time(START);
        env
    }

    /// Loads another program (a mock swap venue, a second product).
    pub fn add_program(&mut self, program_id: Address, so: impl AsRef<Path>) {
        let so = so.as_ref();
        self.svm
            .add_program_from_file(program_id, so)
            .unwrap_or_else(|error| panic!("cannot load {}: {error:?}", so.display()));
    }

    /// Loads the real delegation program from [`dlp_so`]. Returns false
    /// when no binary is found: print a notice and skip the test. With
    /// `REQUIRE_REAL_DLP=1` in the environment it panics instead, so a run
    /// that is meant to exercise the real program cannot pass without it.
    pub fn load_delegation_program(&mut self) -> bool {
        self.load_real_dlp(dlp_so(&self.so_dir), require_real_dlp())
    }

    fn load_real_dlp(&mut self, found: Option<PathBuf>, required: bool) -> bool {
        match found {
            Some(path) => self.add_program(DELEGATION_PROGRAM, path),
            None if required => panic!(
                "REQUIRE_REAL_DLP is set and no delegation program binary was found: set DLP_SO, \
                 put dlp.so in target/deploy, or npm i -g {VALIDATOR_PACKAGE}"
            ),
            None => return false,
        }
        true
    }

    /// Loads the mock delegation program (`mocks/dlp`).
    pub fn load_mock_delegation_program(&mut self) {
        self.svm
            .add_program(DELEGATION_PROGRAM, MOCK_DLP_SO)
            .expect("load the mock delegation program");
    }

    /// Loads MagicBlock's ephemeral SPL token program and the permission
    /// program it calls, from `ESPL_SO` and `PERMISSION_SO` or the validator
    /// package ([`magicblock_so`]). False when one is missing, which
    /// `REQUIRE_REAL_DLP` turns into a panic.
    pub fn load_espl_programs(&mut self) -> bool {
        let found = [
            (ESPL_PROGRAM, magicblock_so("ESPL_SO", ESPL_DUMP)),
            (
                PERMISSION_PROGRAM,
                magicblock_so("PERMISSION_SO", PERMISSION_DUMP),
            ),
        ];
        if found.iter().any(|(_, path)| path.is_none()) {
            assert!(
                !require_real_dlp(),
                "REQUIRE_REAL_DLP is set and the ephemeral SPL or permission program was not \
                 found: set ESPL_SO and PERMISSION_SO, or npm i -g {VALIDATOR_PACKAGE}"
            );
            return false;
        }
        for (id, path) in found {
            self.add_program(id, path.expect("checked"));
        }
        true
    }

    /// Loads the mock Magic program (`mocks/magic`), so commits and
    /// ephemeral-account calls execute. Read what it received with
    /// [`magic_calls`].
    pub fn load_mock_magic_program(&mut self) {
        self.svm
            .add_program(MAGIC_PROGRAM, MOCK_MAGIC_SO)
            .expect("load the mock Magic program");
    }

    /// Loads the recording mock at `program_id`: a stand-in for a program
    /// that is not at hand (the permission program, Hydra, the VRF
    /// program). It accepts every call and records it; read the calls with
    /// [`recorded_calls`].
    pub fn load_recorder(&mut self, program_id: Address) {
        self.svm
            .add_program(program_id, MOCK_MAGIC_SO)
            .expect("load the recording mock");
    }

    /// Prepares `address` for a `create_ephemeral` call against the mock
    /// Magic program: a zeroed, rent-exempt account of `len` bytes that the
    /// mock hands to the calling program. Call it before the instruction
    /// that creates the ephemeral account. (The real Magic program creates
    /// the account itself and charges the sponsor.)
    pub fn stage_ephemeral(&mut self, address: Address, len: usize) {
        assert!(!self.exists(&address), "{address} already exists");
        self.install(address, vec![0; len], MAGIC_PROGRAM);
    }

    /// The ProgramData account of the program under test. LiteSVM loads
    /// programs through the upgradeable loader, with no upgrade authority.
    pub fn program_data(&self) -> Address {
        rollup_kit::account::program_data_address(&self.program_id)
    }

    /// Sets (or with `None` removes) the upgrade authority recorded in the
    /// program's ProgramData account, as a deploy and `solana program
    /// set-upgrade-authority` would. Like the loader, removing it clears only
    /// the option's tag and leaves the old address in the bytes after it.
    pub fn set_upgrade_authority(&mut self, authority: Option<Address>) {
        let address = self.program_data();
        let mut data = self.data(&address);
        assert_eq!(
            data[..4],
            [3, 0, 0, 0],
            "{address} is not a ProgramData account"
        );
        data[12] = u8::from(authority.is_some());
        if let Some(authority) = authority {
            data[13..45].copy_from_slice(authority.as_ref());
        }
        self.set_data(address, data);
    }

    /// Airdrops 10 SOL to `keypair` and returns it.
    pub fn funded(&mut self, keypair: Keypair) -> Keypair {
        self.svm.airdrop(&keypair.pubkey(), 10_000_000_000).unwrap();
        keypair
    }

    pub fn set_time(&mut self, now: i64) {
        self.now = now;
        let mut clock: Clock = self.svm.get_sysvar();
        clock.unix_timestamp = now;
        self.svm.set_sysvar(&clock);
    }

    /// What anyone can do to any address without its key: send it lamports
    /// on Solana. Leaves a system account with no data holding the
    /// rent-exempt minimum, which is how the rollup then shows that address
    /// (`scripts/spike-squat.mjs`), and where the rollup will not create an
    /// account (`rollup_kit::magicblock::require_free`).
    pub fn squat(&mut self, address: Address) {
        self.install(address, vec![], SYSTEM);
    }

    /// Writes a rent-exempt account.
    pub fn install(&mut self, address: Address, data: Vec<u8>, owner: Address) {
        let lamports = self.svm.minimum_balance_for_rent_exemption(data.len());
        self.svm
            .set_account(
                address,
                Account {
                    lamports,
                    data,
                    owner,
                    executable: false,
                    rent_epoch: 0,
                },
            )
            .unwrap();
    }

    /// The account's data; empty when it does not exist.
    pub fn data(&self, address: &Address) -> Vec<u8> {
        self.svm
            .get_account(address)
            .map(|a| a.data)
            .unwrap_or_default()
    }

    pub fn set_data(&mut self, address: Address, data: Vec<u8>) {
        let mut account = self.svm.get_account(&address).expect("account exists");
        account.data = data;
        self.svm.set_account(address, account).unwrap();
    }

    pub fn set_owner(&mut self, address: Address, owner: Address) {
        let mut account = self.svm.get_account(&address).expect("account exists");
        account.owner = owner;
        self.svm.set_account(address, account).unwrap();
    }

    pub fn owner(&self, address: &Address) -> Option<Address> {
        self.svm.get_account(address).map(|a| a.owner)
    }

    pub fn lamports(&self, address: &Address) -> u64 {
        self.svm.get_account(address).map_or(0, |a| a.lamports)
    }

    /// False for an account that was never created or has been closed.
    pub fn exists(&self, address: &Address) -> bool {
        self.lamports(address) > 0
    }

    pub fn get<T: Layout>(&self, address: &Address) -> T {
        read(&self.data(address))
    }

    /// A PDA of the program under test.
    pub fn pda(&self, seeds: &[&[u8]]) -> Address {
        Address::find_program_address(seeds, &self.program_id).0
    }

    /// An instruction for the program under test.
    pub fn ix(&self, data: Vec<u8>, accounts: Vec<AccountMeta>) -> Instruction {
        Instruction {
            program_id: self.program_id,
            accounts,
            data,
        }
    }

    /// Sends one instruction; `signers[0]` pays the fee.
    pub fn send(
        &mut self,
        instruction: Instruction,
        signers: &[&Keypair],
    ) -> Result<TransactionMetadata, String> {
        self.send_all(&[instruction], signers)
    }

    /// Sends several instructions in one transaction; `signers[0]` pays.
    /// A failure is `<transaction error> | <logs>`.
    pub fn send_all(
        &mut self,
        instructions: &[Instruction],
        signers: &[&Keypair],
    ) -> Result<TransactionMetadata, String> {
        self.svm.expire_blockhash();
        self.sent.extend(
            instructions
                .iter()
                .filter(|ix| ix.program_id == self.program_id)
                .cloned(),
        );
        let message = Message::new(instructions, Some(&signers[0].pubkey()));
        let tx = Transaction::new(signers, message, self.svm.latest_blockhash());
        self.svm
            .send_transaction(tx)
            .map_err(|f| format!("{:?} | {}", f.err, f.meta.pretty_logs()))
    }

    /// Sends one instruction signed and paid by [`Env::payer`].
    pub fn send_payer(&mut self, instruction: Instruction) -> Result<TransactionMetadata, String> {
        let payer = self.payer.insecure_clone();
        self.send(instruction, &[&payer])
    }

    /// Creates an SPL mint at `mint` with [`Env::payer`] as its authority.
    pub fn create_mint(&mut self, mint: Address, decimals: u8) {
        self.install(mint, vec![0; Mint::LEN], TOKEN_PROGRAM);
        let authority = self.payer.pubkey();
        let ix = token_ix::initialize_mint2(&TOKEN_PROGRAM, &mint, &authority, None, decimals);
        self.send_payer(ix.unwrap()).expect("initialize the mint");
    }

    /// The owner's canonical associated token account.
    pub fn ata(&self, owner: &Address, mint: &Address) -> Address {
        Address::find_program_address(
            &[owner.as_ref(), TOKEN_PROGRAM.as_ref(), mint.as_ref()],
            &ATA_PROGRAM,
        )
        .0
    }

    /// Mints `amount` into the owner's associated token account, creating
    /// the account first if needed, and returns its address.
    pub fn mint_to(&mut self, mint: &Address, owner: &Address, amount: u64) -> Address {
        let ata = self.ata(owner, mint);
        if !self.exists(&ata) {
            self.install(ata, vec![0; TokenAccount::LEN], TOKEN_PROGRAM);
            let ix = token_ix::initialize_account3(&TOKEN_PROGRAM, &ata, mint, owner);
            self.send_payer(ix.unwrap())
                .expect("initialize the token account");
        }
        if amount > 0 {
            let authority = self.payer.pubkey();
            let ix = token_ix::mint_to(&TOKEN_PROGRAM, mint, &ata, &authority, &[], amount);
            self.send_payer(ix.unwrap()).expect("mint");
        }
        ata
    }

    /// The balance of a token account; 0 when it does not exist.
    pub fn token_balance(&self, address: &Address) -> u64 {
        TokenAccount::unpack(&self.data(address)).map_or(0, |account| account.amount)
    }

    /// [`delegation_tail`] for an account of the program under test.
    pub fn delegation_tail(&self, account: &Address) -> Vec<AccountMeta> {
        delegation_tail(&self.program_id, account)
    }

    /// Held by the delegation program, as mainnet shows a delegated account.
    pub fn is_delegated(&self, account: &Address) -> bool {
        self.owner(account) == Some(DELEGATION_PROGRAM)
    }

    /// Shows delegated accounts the way the rollup does: under their owner
    /// program, so rollup instructions can write them.
    pub fn enter_rollup(&mut self, accounts: &[Address]) {
        for account in accounts {
            assert!(self.is_delegated(account), "{account} is not delegated");
            self.set_owner(*account, self.program_id);
        }
    }

    /// Back to the mainnet view: the delegation program holds the accounts,
    /// with whatever the rollup last wrote (as after a commit).
    pub fn leave_rollup(&mut self, accounts: &[Address]) {
        for account in accounts {
            self.set_owner(*account, DELEGATION_PROGRAM);
        }
    }

    /// Sends each post-commit action of `call` as a mainnet transaction paid
    /// by [`Env::payer`], the way the validator would after the commit.
    /// Call [`Env::leave_rollup`] for the committed accounts first.
    pub fn run_actions(&mut self, call: &MagicCall) -> Result<Vec<TransactionMetadata>, String> {
        call.actions()
            .into_iter()
            .map(|action| self.send_payer(action))
            .collect()
    }

    /// Has the mock delegation program undelegate `account` (seeds without
    /// the bump): it calls the program's undelegate callback with the
    /// account's current bytes, as the real program does after a
    /// commit-and-undelegate lands.
    pub fn mock_undelegate(
        &mut self,
        account: &Address,
        seeds: &[&[u8]],
    ) -> Result<TransactionMetadata, String> {
        let buffer = Address::find_program_address(
            &[magicblock::UNDELEGATE_BUFFER_TAG, account.as_ref()],
            &DELEGATION_PROGRAM,
        )
        .0;
        let mut data = u64::MAX.to_le_bytes().to_vec();
        data.extend_from_slice(&(seeds.len() as u32).to_le_bytes());
        for seed in seeds {
            data.extend_from_slice(&(seed.len() as u32).to_le_bytes());
            data.extend_from_slice(seed);
        }
        let payer = self.payer.pubkey();
        self.send_payer(Instruction {
            program_id: DELEGATION_PROGRAM,
            accounts: vec![
                w(*account),
                w(buffer),
                ws(payer),
                r(self.program_id),
                r(SYSTEM),
            ],
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: Address = Address::new_from_array([42; 32]);
    const MINT: Address = Address::new_from_array([2; 32]);

    /// The recording mock as the program under test: it accepts anything.
    fn env() -> Env {
        Env::from_bytes(PROGRAM, MOCK_MAGIC_SO, PathBuf::new())
    }

    #[test]
    fn tokens_mint_into_the_canonical_account_and_move() {
        let mut env = env();
        let alice = env.funded(Keypair::new());
        let bob = Keypair::new().pubkey();
        env.create_mint(MINT, 6);
        let from = env.mint_to(&MINT, &alice.pubkey(), 500);
        assert_eq!(from, env.ata(&alice.pubkey(), &MINT));
        assert_eq!(env.owner(&from), Some(TOKEN_PROGRAM));
        assert_eq!(env.token_balance(&from), 500);
        // A second mint tops the same account up; zero only opens one.
        env.mint_to(&MINT, &alice.pubkey(), 250);
        let to = env.mint_to(&MINT, &bob, 0);
        assert_eq!((env.token_balance(&from), env.token_balance(&to)), (750, 0));
        assert_eq!(env.token_balance(&bob), 0, "not a token account");

        let transfer = token_ix::transfer(&TOKEN_PROGRAM, &from, &to, &alice.pubkey(), &[], 300);
        env.send(transfer.unwrap(), &[&alice]).unwrap();
        assert_eq!(
            (env.token_balance(&from), env.token_balance(&to)),
            (450, 300)
        );
        // The token program refuses an overdraft, and the harness reports it.
        let overdraft = token_ix::transfer(&TOKEN_PROGRAM, &from, &to, &alice.pubkey(), &[], 451);
        assert_err(
            env.send(overdraft.unwrap(), &[&alice]),
            ProgramError::Custom(1),
        );
        assert!(
            env.sent.is_empty(),
            "only calls to the program under test are kept"
        );
    }

    #[test]
    fn accounts_can_be_written_read_and_moved_between_owners() {
        let mut env = env();
        let address = Address::new_from_array([7; 32]);
        assert!(!env.exists(&address));
        assert_eq!((env.data(&address), env.owner(&address)), (vec![], None));
        env.install(address, vec![1, 2, 3], PROGRAM);
        assert!(env.exists(&address) && env.lamports(&address) > 0);
        assert_eq!(
            (env.data(&address), env.owner(&address)),
            (vec![1, 2, 3], Some(PROGRAM))
        );
        env.set_data(address, vec![9; 3]);
        env.set_owner(address, DELEGATION_PROGRAM);
        assert_eq!(env.data(&address), [9; 3]);
        assert!(env.is_delegated(&address));
        env.enter_rollup(&[address]);
        assert_eq!(env.owner(&address), Some(PROGRAM));
        env.leave_rollup(&[address]);
        assert!(env.is_delegated(&address));
        assert_eq!(
            env.pda(&[b"x"]),
            Address::find_program_address(&[b"x"], &PROGRAM).0
        );
    }

    #[test]
    fn the_clock_is_what_the_test_sets() {
        let mut env = env();
        assert_eq!(env.now, START);
        assert_eq!(env.svm.get_sysvar::<Clock>().unix_timestamp, START);
        env.set_time(START + 90);
        assert_eq!(
            (env.now, env.svm.get_sysvar::<Clock>().unix_timestamp),
            (START + 90, START + 90)
        );
    }

    #[test]
    fn calls_are_recorded_with_their_accounts() {
        let mut env = env();
        let other = Address::new_from_array([43; 32]);
        env.load_recorder(other);
        let payer = env.payer.pubkey();
        let first = env.ix(vec![1, 2, 3], vec![ws(payer), r(SYSTEM)]);
        let second = Instruction {
            program_id: other,
            accounts: vec![w(payer)],
            data: vec![],
        };
        let meta = env
            .send_all(&[first.clone(), second], &[&env.payer.insecure_clone()])
            .unwrap();
        let calls = recorded_calls(&meta, &PROGRAM);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].data, [1, 2, 3]);
        assert_eq!(
            calls[0].accounts[0],
            CallAccount {
                address: payer,
                owner: SYSTEM,
                is_signer: true,
                is_writable: true
            }
        );
        let system = &calls[0].accounts[1];
        assert_eq!(
            (system.address, system.is_signer, system.is_writable),
            (SYSTEM, false, false)
        );
        assert_eq!(
            system.owner.to_string(),
            "NativeLoader1111111111111111111111111111111"
        );
        assert_eq!(calls[0].accounts.len(), 2);
        // Each program's calls are read on their own.
        let calls = recorded_calls(&meta, &other);
        assert_eq!(
            (calls.len(), calls[0].data.len(), calls[0].accounts.len()),
            (1, 0, 1)
        );
        assert!(magic_calls(&meta).is_empty());
        assert_eq!(env.sent, [first]);
    }

    #[test]
    fn a_refusal_is_matched_exactly() {
        let ok: Result<TransactionMetadata, String> =
            Err("InstructionError(0, Custom(27396)) | Program log: Custom(1)".into());
        assert_err(ok.clone(), ProgramError::Custom(27396));
        assert_eq!(code(ProgramError::Custom(7)), "Custom(7)");
        assert_eq!(
            code(ProgramError::MissingRequiredSignature),
            "MissingRequiredSignature"
        );
        // The logs do not count, nor does a code that merely starts the same.
        for wrong in [
            ProgramError::Custom(1),
            ProgramError::Custom(2739),
            ProgramError::InvalidArgument,
        ] {
            let result = ok.clone();
            assert!(std::panic::catch_unwind(move || assert_err(result, wrong)).is_err());
        }
        let builtin: Result<TransactionMetadata, String> =
            Err("InstructionError(0, MissingRequiredSignature) | logs".into());
        assert_err(builtin, ProgramError::MissingRequiredSignature);
    }

    #[test]
    fn paths_come_from_the_environment_or_the_default() {
        // No other test in this crate reads these variables.
        std::env::remove_var("SBF_OUT_DIR");
        assert_eq!(
            so_path("/repo/target/deploy", "counter"),
            Path::new("/repo/target/deploy/counter.so")
        );
        std::env::set_var("SBF_OUT_DIR", "/elsewhere");
        assert_eq!(
            so_path("/repo/target/deploy", "counter"),
            Path::new("/elsewhere/counter.so")
        );
        // An empty variable is the same as none.
        std::env::set_var("SBF_OUT_DIR", "");
        assert_eq!(
            so_path("/repo/target/deploy", "counter"),
            Path::new("/repo/target/deploy/counter.so")
        );
        std::env::remove_var("SBF_OUT_DIR");

        std::env::set_var("DLP_SO", env!("CARGO_MANIFEST_DIR"));
        assert_eq!(
            dlp_so("/nowhere"),
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        );
        // A path that does not exist falls through to the kit's own
        // directory, then to the validator package.
        std::env::set_var("DLP_SO", "/nowhere/dlp.so");
        let fallback = Path::new(KIT_DEPLOY_DIR).join("dlp.so");
        assert_eq!(
            dlp_so("/nowhere"),
            fallback.exists().then_some(fallback).or_else(npm_dlp_so)
        );
        std::env::remove_var("DLP_SO");
    }

    #[test]
    fn magicblock_programs_are_found_by_variable_then_beside_the_delegation_program() {
        std::env::set_var("ESPL_SO_TEST", env!("CARGO_MANIFEST_DIR"));
        assert_eq!(
            magicblock_so("ESPL_SO_TEST", ESPL_DUMP),
            Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        );
        std::env::set_var("ESPL_SO_TEST", "/nowhere/espl.so");
        let beside = npm_dlp_so().map(|dlp| dlp.with_file_name(ESPL_DUMP));
        assert_eq!(
            magicblock_so("ESPL_SO_TEST", ESPL_DUMP),
            beside.filter(|p| p.is_file())
        );
        assert_eq!(magicblock_so("ESPL_SO_TEST", "no-such-program.so"), None);
        std::env::remove_var("ESPL_SO_TEST");
    }

    /// A fresh directory under the system's temporary one.
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rollup-kit-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_delegation_program_is_searched_for_in_order() {
        let dir = scratch("order");
        let (from_env, here, kit) = (dir.join("env.so"), dir.join("here.so"), dir.join("kit.so"));
        let candidates = [here.clone(), kit.clone()];
        let find = |from_env: Option<&PathBuf>| locate_dlp(from_env.cloned(), &candidates);
        assert_eq!(find(Some(&from_env)), None, "nothing exists yet");

        std::fs::write(&kit, b"kit").unwrap();
        assert_eq!(find(Some(&from_env)), Some(kit.clone()));
        std::fs::write(&here, b"here").unwrap();
        assert_eq!(
            find(Some(&from_env)),
            Some(here.clone()),
            "the caller's own first"
        );
        assert_eq!(
            find(Some(&PathBuf::new())),
            Some(here.clone()),
            "empty is unset"
        );
        assert_eq!(find(None), Some(here));
        std::fs::write(&from_env, b"env").unwrap();
        assert_eq!(find(Some(&from_env)), Some(from_env), "the variable wins");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_validator_package_is_searched_for_the_delegation_program() {
        let root = scratch("npm");
        assert_eq!(dlp_in_node_modules(&root), None, "no package");
        let package = root.join(VALIDATOR_PACKAGE);
        // Version 2.0.3 keeps it in bin/local-dumps; a few levels of the
        // package are searched, in case another version moves it.
        let dumps = package.join("bin/local-dumps");
        std::fs::create_dir_all(&dumps).unwrap();
        std::fs::write(dumps.join("other.so"), b"x").unwrap();
        assert_eq!(dlp_in_node_modules(&root), None, "package without the file");
        std::fs::write(dumps.join(DLP_DUMP), b"x").unwrap();
        assert_eq!(dlp_in_node_modules(&root), Some(dumps.join(DLP_DUMP)));
        // The same file name in another package does not count.
        let stray = root.join("@other/package");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join(DLP_DUMP), b"x").unwrap();
        std::fs::remove_dir_all(&package).unwrap();
        assert_eq!(dlp_in_node_modules(&root), None);
        // Too deep to be the package's own file, or in a dependency.
        for elsewhere in ["a/b/c/d/e", "node_modules/dep"] {
            let elsewhere = package.join(elsewhere);
            std::fs::create_dir_all(&elsewhere).unwrap();
            std::fs::write(elsewhere.join(DLP_DUMP), b"x").unwrap();
        }
        assert_eq!(dlp_in_node_modules(&root), None);
        std::fs::write(package.join("a/b/c/d").join(DLP_DUMP), b"x").unwrap();
        assert_eq!(
            dlp_in_node_modules(&root),
            Some(package.join("a/b/c/d").join(DLP_DUMP))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_delegation_program_is_a_skip_or_a_failure_when_required() {
        let mut harness = env();
        assert!(!harness.load_real_dlp(None, false), "a skip");
        assert!(harness.svm.get_account(&DELEGATION_PROGRAM).is_none());
        let required = std::panic::AssertUnwindSafe(move || harness.load_real_dlp(None, true));
        let panic = std::panic::catch_unwind(required).unwrap_err();
        let message = panic.downcast_ref::<String>().expect("a message");
        assert!(message.contains("REQUIRE_REAL_DLP"), "{message}");

        // A binary that is found is loaded, required or not.
        let dir = scratch("load");
        let so = dir.join("dlp.so");
        std::fs::write(&so, MOCK_DLP_SO).unwrap();
        for required in [false, true] {
            let mut harness = env();
            assert!(harness.load_real_dlp(Some(so.clone()), required));
            let program = harness
                .svm
                .get_account(&DELEGATION_PROGRAM)
                .expect("loaded");
            assert!(program.executable);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_requirement_is_read_from_the_environment() {
        // No other test in this crate reads this variable.
        for (value, required) in [("1", true), ("true", true), ("0", false), ("", false)] {
            std::env::set_var("REQUIRE_REAL_DLP", value);
            assert_eq!(require_real_dlp(), required, "{value:?}");
        }
        std::env::remove_var("REQUIRE_REAL_DLP");
        assert!(!require_real_dlp());
    }

    #[test]
    fn tails_are_in_the_order_the_kit_parses() {
        let account = Address::new_from_array([5; 32]);
        let tail = delegation_tail(&PROGRAM, &account);
        assert_eq!(tail.len(), 5);
        assert_eq!(
            tail[0],
            w(Address::find_program_address(&[b"buffer", account.as_ref()], &PROGRAM).0)
        );
        assert_eq!(
            (tail[3].clone(), tail[4].clone()),
            (r(DELEGATION_PROGRAM), r(PROGRAM))
        );
        let commit = commit_tail(&[7; 32]);
        assert_eq!(
            commit,
            [
                w(MAGIC_CONTEXT),
                w(magicblock::fee_vault_address(&[7; 32])),
                r(MAGIC_PROGRAM)
            ]
        );
    }
}
