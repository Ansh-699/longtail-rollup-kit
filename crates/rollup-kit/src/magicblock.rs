//! Hand-rolled MagicBlock CPIs, lifted from Equinox v2 `magicblock.rs`.
//! The official API crates link `std`, which the SBF loader rejects, so the
//! wire bytes are encoded here and checked byte-for-byte against
//! `magicblock-delegation-program-api` 3.1.0 and
//! `magicblock-magic-program-api` 0.10.1 in `tests/encodings.rs`.
//!
//! Nothing here checks whether the program runs in rollup mode: the caller
//! skips these calls when its configured validator is all zeros (local
//! mode), so LiteSVM can execute every instruction.

use pinocchio::{
    cpi::{invoke_signed, invoke_signed_with_bounds, Seed, Signer},
    error::ProgramError,
    instruction::{InstructionAccount, InstructionView},
    AccountView, Address, ProgramResult,
};

use crate::{
    account::{bytes, bytes_mut, create_pda},
    Error,
};

/// `DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh`.
pub const DELEGATION_PROGRAM_ID: Address = Address::new_from_array([
    181, 183, 0, 225, 242, 87, 58, 192, 204, 6, 34, 1, 52, 74, 207, 151, 184, 53, 6, 235, 140, 229,
    25, 152, 204, 98, 126, 24, 147, 128, 167, 62,
]);
/// `Magic11111111111111111111111111111111111111`.
pub const MAGIC_PROGRAM_ID: Address = Address::new_from_array([
    5, 69, 180, 36, 176, 218, 112, 149, 236, 185, 214, 222, 195, 119, 215, 40, 145, 182, 231, 142,
    146, 234, 18, 214, 223, 187, 58, 64, 0, 0, 0, 0,
]);
/// `MagicContext1111111111111111111111111111111`.
pub const MAGIC_CONTEXT_ID: Address = Address::new_from_array([
    5, 69, 180, 36, 196, 165, 40, 191, 95, 180, 3, 47, 68, 82, 130, 142, 187, 56, 171, 193, 210,
    220, 151, 247, 63, 139, 148, 84, 128, 0, 0, 0,
]);
/// `MagicVau1t999999999999999999999999999999999`: receives ephemeral rent.
pub const EPHEMERAL_VAULT_ID: Address = Address::new_from_array([
    5, 69, 180, 36, 224, 197, 24, 97, 240, 41, 76, 112, 66, 34, 84, 78, 202, 127, 133, 79, 194,
    135, 136, 166, 123, 118, 113, 80, 62, 224, 143, 184,
]);

pub const DELEGATE_BUFFER_TAG: &[u8] = b"buffer";
pub const DELEGATION_RECORD_TAG: &[u8] = b"delegation";
pub const DELEGATION_METADATA_TAG: &[u8] = b"delegation-metadata";
pub const MAGIC_FEE_VAULT_TAG: &[u8] = b"magic-fee-vault";
pub const ESCROW_TAG: &[u8] = b"balance";

/// `DelegateArgs.commit_frequency_ms`: "commit if the owning program does
/// not". Programs built on the kit commit on outcomes, so ask for the
/// longest interval the field allows (about 49 days).
pub const COMMIT_FREQUENCY_MS: u32 = u32::MAX;

/// `MagicBlockInstruction` bincode variant tags (u32 LE).
const SCHEDULE_INTENT_BUNDLE: u32 = 11;
const CREATE_EPHEMERAL_ACCOUNT: u32 = 12;
const CLOSE_EPHEMERAL_ACCOUNT: u32 = 14;

/// Discriminator the delegation program uses to call back into the owner
/// program when it undelegates an account (`dlp_api` 3.1.0
/// `EXTERNAL_UNDELEGATE_DISCRIMINATOR`).
pub const EXTERNAL_UNDELEGATE_DISCRIMINATOR: [u8; 8] = [196, 28, 41, 206, 48, 37, 51, 167];
pub const UNDELEGATE_BUFFER_TAG: &[u8] = b"undelegate-buffer";

/// The escrow index used for post-commit actions (the SDK default).
pub const ACTION_ESCROW_INDEX: u8 = 255;
pub const ACTION_COMPUTE_UNITS: u32 = 120_000;

/// A delegated account has at most this many seeds (without the bump), each
/// at most `MAX_SEED_LEN` bytes: the undelegate callback takes no more.
pub const MAX_SEEDS: usize = 4;
pub const MAX_SEED_LEN: usize = 32;
pub const MAX_SEEDS_PAYLOAD: usize = 4 + MAX_SEEDS * (4 + MAX_SEED_LEN);
pub const DELEGATE_DATA_MAX: usize = 8 + 4 + MAX_SEEDS_PAYLOAD + 1 + 32;

/// Borsh `Vec<Vec<u8>>` of the PDA seeds (without the bump). Refuses what
/// [`parse_seeds`] would refuse, so an account that delegates can always
/// come back.
pub fn encode_seeds(
    seeds: &[&[u8]],
    out: &mut [u8; MAX_SEEDS_PAYLOAD],
) -> Result<usize, ProgramError> {
    if seeds.is_empty() || seeds.len() > MAX_SEEDS {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let mut at = 4;
    out[0..4].copy_from_slice(&(seeds.len() as u32).to_le_bytes());
    for seed in seeds {
        if seed.len() > MAX_SEED_LEN {
            return Err(Error::MagicBlockInvalidAccount.into());
        }
        let end = at + 4 + seed.len();
        out[at..at + 4].copy_from_slice(&(seed.len() as u32).to_le_bytes());
        out[at + 4..end].copy_from_slice(seed);
        at = end;
    }
    Ok(at)
}

/// Delegation program `Delegate` data: `u64 discriminator (0) ||
/// borsh(DelegateArgs { commit_frequency_ms, seeds, validator: Some(v) })`.
pub fn encode_delegate_data(
    seeds: &[&[u8]],
    validator: &Address,
    out: &mut [u8; DELEGATE_DATA_MAX],
) -> Result<usize, ProgramError> {
    let mut payload = [0u8; MAX_SEEDS_PAYLOAD];
    let len = encode_seeds(seeds, &mut payload)?;
    out[0..8].copy_from_slice(&0u64.to_le_bytes());
    out[8..12].copy_from_slice(&COMMIT_FREQUENCY_MS.to_le_bytes());
    out[12..12 + len].copy_from_slice(&payload[..len]);
    out[12 + len] = 1;
    out[13 + len..45 + len].copy_from_slice(validator.as_ref());
    Ok(45 + len)
}

/// The accounts a creating instruction appends to delegate one new PDA:
/// `[buffer (w), delegation_record (w), delegation_metadata (w),
/// delegation_program, this_program]`.
pub struct DelegationTail<'a> {
    pub buffer: &'a AccountView,
    pub record: &'a AccountView,
    pub metadata: &'a AccountView,
    pub delegation_program: &'a AccountView,
    pub owner_program: &'a AccountView,
}

impl<'a> DelegationTail<'a> {
    pub const LEN: usize = 5;

    pub fn parse(accounts: &'a [AccountView]) -> Result<Self, ProgramError> {
        let [buffer, record, metadata, delegation_program, owner_program, ..] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        Ok(Self {
            buffer,
            record,
            metadata,
            delegation_program,
            owner_program,
        })
    }
}

/// Delegates a program PDA to `validator`: copy its data into the
/// `["buffer", account]` PDA, zero and hand the account to the system
/// program, assign it to the delegation program with the account's own
/// seeds, then CPI `Delegate`. The buffer's lamports go back to the payer.
///
/// `seeds` are the account's seeds without the bump; `account_signer` is the
/// same seeds with it.
#[allow(clippy::too_many_arguments)]
pub fn delegate(
    program_id: &Address,
    account: &AccountView,
    seeds: &[&[u8]],
    account_signer: &Signer,
    payer: &AccountView,
    system_program: &AccountView,
    tail: &DelegationTail,
    validator: &Address,
) -> ProgramResult {
    if *tail.delegation_program.address() != DELEGATION_PROGRAM_ID
        || tail.owner_program.address() != program_id
        || *system_program.address() != pinocchio_system::ID
        || *validator == Address::default()
    {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let (buffer_address, buffer_bump) = Address::find_program_address(
        &[DELEGATE_BUFFER_TAG, account.address().as_ref()],
        program_id,
    );
    if *tail.buffer.address() != buffer_address {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let size = account.data_len();
    let bump = [buffer_bump];
    let buffer_seeds = crate::seeds!(DELEGATE_BUFFER_TAG, account.address().as_ref(), &bump);
    create_pda(
        payer,
        tail.buffer,
        size,
        program_id,
        &[Signer::from(&buffer_seeds)],
    )?;
    bytes_mut(tail.buffer).copy_from_slice(bytes(account));
    bytes_mut(account).fill(0);

    let mut owned = account.clone();
    unsafe { owned.assign(&pinocchio_system::ID) };
    let assign_metas = [InstructionAccount::writable_signer(account.address())];
    let mut assign_data = [0u8; 36];
    assign_data[0] = 1; // SystemInstruction::Assign
    assign_data[4..36].copy_from_slice(DELEGATION_PROGRAM_ID.as_ref());
    invoke_signed(
        &InstructionView {
            program_id: &pinocchio_system::ID,
            accounts: &assign_metas,
            data: &assign_data,
        },
        &[account],
        core::slice::from_ref(account_signer),
    )?;

    let mut data = [0u8; DELEGATE_DATA_MAX];
    let len = encode_delegate_data(seeds, validator, &mut data)?;
    let metas = [
        InstructionAccount::writable_signer(payer.address()),
        InstructionAccount::writable_signer(account.address()),
        InstructionAccount::readonly(program_id),
        InstructionAccount::writable(tail.buffer.address()),
        InstructionAccount::writable(tail.record.address()),
        InstructionAccount::writable(tail.metadata.address()),
        InstructionAccount::readonly(system_program.address()),
    ];
    invoke_signed(
        &InstructionView {
            program_id: &DELEGATION_PROGRAM_ID,
            accounts: &metas,
            data: &data[..len],
        },
        &[
            payer,
            account,
            tail.owner_program,
            tail.buffer,
            tail.record,
            tail.metadata,
            system_program,
        ],
        core::slice::from_ref(account_signer),
    )?;

    // Close the buffer: empty it, hand it to the system program, and send its
    // lamports back with a System transfer signed by its own seeds. Crediting
    // the payer by writing its lamports field makes the runtime reject the
    // instruction as unbalanced once the CPIs above have run.
    let refund = tail.buffer.lamports();
    let mut buffer = tail.buffer.clone();
    // SAFETY: nothing borrows the buffer's data; shrinking `data_len` to zero
    // is how a program deallocates an account it owns.
    unsafe { (*buffer.account_mut_ptr()).data_len = 0 };
    unsafe { buffer.assign(&pinocchio_system::ID) };
    pinocchio_system::instructions::Transfer {
        from: tail.buffer,
        to: payer,
        lamports: refund,
    }
    .invoke_signed(&[Signer::from(&buffer_seeds)])
}

/// `["magic-fee-vault", validator]` under the delegation program.
pub fn fee_vault_address(validator: &[u8; 32]) -> Address {
    Address::find_program_address(&[MAGIC_FEE_VAULT_TAG, validator], &DELEGATION_PROGRAM_ID).0
}

/// The common accounts of a paid commit: the program's delegated fee payer
/// signs, the validator's magic fee vault pays the commit fee. A committing
/// instruction appends `[magic_context (w), fee_vault (w), magic_program]`.
pub struct Commit<'a> {
    pub payer: &'a AccountView,
    pub magic_context: &'a AccountView,
    pub fee_vault: &'a AccountView,
    pub magic_program: &'a AccountView,
}

impl<'a> Commit<'a> {
    pub const LEN: usize = 3;

    pub fn parse(
        accounts: &'a [AccountView],
        payer: &'a AccountView,
        validator: &[u8; 32],
    ) -> Result<Self, ProgramError> {
        let [magic_context, fee_vault, magic_program, ..] = accounts else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };
        if *magic_context.address() != MAGIC_CONTEXT_ID
            || !magic_context.is_writable()
            || *magic_program.address() != MAGIC_PROGRAM_ID
            || !fee_vault.is_writable()
            || *fee_vault.address() != fee_vault_address(validator)
        {
            return Err(Error::MagicBlockInvalidAccount.into());
        }
        Ok(Self {
            payer,
            magic_context,
            fee_vault,
            magic_program,
        })
    }

    /// Schedules a commit-only intent for `member` (account index 3).
    pub fn commit(&self, member: &AccountView, payer_signer: &Signer) -> ProgramResult {
        let data = encode_commit(3);
        let metas = [
            InstructionAccount::writable_signer(self.payer.address()),
            InstructionAccount::writable(self.magic_context.address()),
            InstructionAccount::writable(self.fee_vault.address()),
            InstructionAccount::writable(member.address()),
        ];
        invoke_signed_with_bounds::<4, _>(
            &InstructionView {
                program_id: &MAGIC_PROGRAM_ID,
                accounts: &metas,
                data: &data,
            },
            &[self.payer, self.magic_context, self.fee_vault, member],
            core::slice::from_ref(payer_signer),
        )
    }

    /// Schedules one commit-only intent for two accounts: `first` and
    /// `second`, or `first` and the fee payer itself when `second` is the
    /// payer. One intent instead of two `commit` calls (or a `commit` and a
    /// `commit_payer`), so one commit fee once the free ones are used.
    pub fn commit_two(
        &self,
        first: &AccountView,
        second: &AccountView,
        payer_signer: &Signer,
    ) -> ProgramResult {
        let second_is_payer = second.address() == self.payer.address();
        let (data, len) = encode_commit_indices(if second_is_payer { &[3, 0] } else { &[3, 4] })?;
        let metas = [
            InstructionAccount::writable_signer(self.payer.address()),
            InstructionAccount::writable(self.magic_context.address()),
            InstructionAccount::writable(self.fee_vault.address()),
            InstructionAccount::writable(first.address()),
            InstructionAccount::writable(second.address()),
        ];
        let n = if second_is_payer { 4 } else { 5 };
        invoke_signed_with_bounds::<5, _>(
            &InstructionView {
                program_id: &MAGIC_PROGRAM_ID,
                accounts: &metas[..n],
                data: &data[..len],
            },
            &[
                self.payer,
                self.magic_context,
                self.fee_vault,
                first,
                second,
            ][..n],
            core::slice::from_ref(payer_signer),
        )
    }

    /// Schedules a commit-only intent for the fee payer itself (index 0).
    pub fn commit_payer(&self, payer_signer: &Signer) -> ProgramResult {
        let data = encode_commit(0);
        let metas = [
            InstructionAccount::writable_signer(self.payer.address()),
            InstructionAccount::writable(self.magic_context.address()),
            InstructionAccount::writable(self.fee_vault.address()),
        ];
        invoke_signed_with_bounds::<3, _>(
            &InstructionView {
                program_id: &MAGIC_PROGRAM_ID,
                accounts: &metas,
                data: &data,
            },
            &[self.payer, self.magic_context, self.fee_vault],
            core::slice::from_ref(payer_signer),
        )
    }

    /// Schedules a commit of `first` (and `second`) that hands them back to
    /// this program on mainnet through [`external_undelegate`].
    pub fn commit_and_undelegate(
        &self,
        first: &AccountView,
        second: Option<&AccountView>,
        payer_signer: &Signer,
    ) -> ProgramResult {
        let count = 1 + second.is_some() as u8;
        let (data, len) = encode_commit_and_undelegate(count)?;
        let last = second.unwrap_or(first);
        let metas = [
            InstructionAccount::writable_signer(self.payer.address()),
            InstructionAccount::writable(self.magic_context.address()),
            InstructionAccount::writable(self.fee_vault.address()),
            InstructionAccount::writable(first.address()),
            InstructionAccount::writable(last.address()),
        ];
        let n = 3 + count as usize;
        invoke_signed_with_bounds::<5, _>(
            &InstructionView {
                program_id: &MAGIC_PROGRAM_ID,
                accounts: &metas[..n],
                data: &data[..len],
            },
            &[self.payer, self.magic_context, self.fee_vault, first, last][..n],
            core::slice::from_ref(payer_signer),
        )
    }

    /// Schedules a commit of `member` with one post-commit action calling
    /// `destination` on mainnet with `action_data` over `action_accounts`
    /// (`(address, writable)`). The payer (index 0) is the action's escrow
    /// authority: `["balance", payer, 255]` under the delegation program
    /// pays for it.
    ///
    /// The action is not atomic with the commit. Its target must be
    /// permissionless, idempotent and read only committed state, so anyone
    /// can send it again when the action is dropped.
    pub fn commit_with_action(
        &self,
        member: &AccountView,
        payer_signer: &Signer,
        destination: &Address,
        action_data: &[u8],
        action_accounts: &[(&Address, bool)],
    ) -> ProgramResult {
        let mut data = [0u8; ACTION_COMMIT_DATA_MAX];
        let len = encode_commit_with_action(destination, action_data, action_accounts, &mut data)?;
        let metas = [
            InstructionAccount::writable_signer(self.payer.address()),
            InstructionAccount::writable(self.magic_context.address()),
            InstructionAccount::writable(self.fee_vault.address()),
            InstructionAccount::writable(member.address()),
        ];
        invoke_signed_with_bounds::<4, _>(
            &InstructionView {
                program_id: &MAGIC_PROGRAM_ID,
                accounts: &metas,
                data: &data[..len],
            },
            &[self.payer, self.magic_context, self.fee_vault, member],
            core::slice::from_ref(payer_signer),
        )
    }

    /// Schedules a commit of `member` that hands it back to this program on
    /// mainnet and then calls `destination` there with `action_data` over
    /// `action_accounts` (`(address, writable)`), paid like the action of
    /// [`Commit::commit_with_action`].
    ///
    /// The action hangs on the undelegation, not on the commit, so its
    /// target may write the account: it runs once the account is back with
    /// its program. It is not atomic with either step. Its target must be
    /// permissionless and idempotent, so anyone can send it again.
    pub fn commit_and_undelegate_with_action(
        &self,
        member: &AccountView,
        payer_signer: &Signer,
        destination: &Address,
        action_data: &[u8],
        action_accounts: &[(&Address, bool)],
    ) -> ProgramResult {
        let mut data = [0u8; UNDELEGATE_ACTION_DATA_MAX];
        let len = encode_commit_and_undelegate_with_action(
            destination,
            action_data,
            action_accounts,
            &mut data,
        )?;
        let metas = [
            InstructionAccount::writable_signer(self.payer.address()),
            InstructionAccount::writable(self.magic_context.address()),
            InstructionAccount::writable(self.fee_vault.address()),
            InstructionAccount::writable(member.address()),
        ];
        invoke_signed_with_bounds::<4, _>(
            &InstructionView {
                program_id: &MAGIC_PROGRAM_ID,
                accounts: &metas,
                data: &data[..len],
            },
            &[self.payer, self.magic_context, self.fee_vault, member],
            core::slice::from_ref(payer_signer),
        )
    }
}

/// `ScheduleIntentBundle(MagicIntentBundleArgs { commit:
/// Some(Standalone(vec![index])), .. None, standalone_actions: vec![] })`.
pub const COMMIT_DATA_LEN: usize = 4 + 1 + 4 + 8 + 1 + 3 + 8;

pub fn encode_commit(index: u8) -> [u8; COMMIT_DATA_LEN] {
    let mut out = [0u8; COMMIT_DATA_LEN];
    out[0..4].copy_from_slice(&SCHEDULE_INTENT_BUNDLE.to_le_bytes());
    out[4] = 1; // commit: Some
                // CommitTypeArgs::Standalone = 0 (u32), then Vec<u8> of one index.
    out[9..17].copy_from_slice(&1u64.to_le_bytes());
    out[17] = index;
    // commit_and_undelegate, commit_finalize, commit_finalize_and_undelegate:
    // None; standalone_actions: empty Vec.
    out
}

pub const COMMIT_INDICES_DATA_MAX: usize = COMMIT_DATA_LEN + 1;

/// `ScheduleIntentBundle(MagicIntentBundleArgs { commit:
/// Some(Standalone(indices)), .. })`: one intent that commits each of one
/// or two accounts, by their index in the call's accounts.
pub fn encode_commit_indices(
    indices: &[u8],
) -> Result<([u8; COMMIT_INDICES_DATA_MAX], usize), ProgramError> {
    if !(1..=2).contains(&indices.len()) {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let mut out = [0u8; COMMIT_INDICES_DATA_MAX];
    let mut w = Writer {
        out: &mut out,
        at: 0,
    };
    w.put(&SCHEDULE_INTENT_BUNDLE.to_le_bytes());
    w.put(&[1]); // commit: Some
    w.put(&0u32.to_le_bytes()); // CommitTypeArgs::Standalone
    w.put(&(indices.len() as u64).to_le_bytes());
    w.put(indices);
    w.put(&[0, 0, 0]); // commit_and_undelegate, commit_finalize, commit_finalize_and_undelegate: None
    w.put(&0u64.to_le_bytes()); // standalone_actions: empty
    let len = w.at;
    Ok((out, len))
}

pub const UNDELEGATE_DATA_MAX: usize = 4 + 1 + 1 + 4 + 8 + 2 + 4 + 1 + 1 + 8;

/// `ScheduleIntentBundle { commit_and_undelegate: Some(CommitAndUndelegateArgs
/// { commit_type: Standalone([3, 4, ..]), undelegate_type: Standalone }) }`
/// for `count` (1 or 2) accounts from index 3.
pub fn encode_commit_and_undelegate(
    count: u8,
) -> Result<([u8; UNDELEGATE_DATA_MAX], usize), ProgramError> {
    if !(1..=2).contains(&count) {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let mut out = [0u8; UNDELEGATE_DATA_MAX];
    let mut w = Writer {
        out: &mut out,
        at: 0,
    };
    w.put(&SCHEDULE_INTENT_BUNDLE.to_le_bytes());
    w.put(&[0, 1]); // commit: None, commit_and_undelegate: Some
    w.put(&0u32.to_le_bytes()); // CommitTypeArgs::Standalone
    w.put(&u64::from(count).to_le_bytes());
    for i in 0..count {
        w.put(&[3 + i]);
    }
    w.put(&0u32.to_le_bytes()); // UndelegateTypeArgs::Standalone
    w.put(&[0, 0]); // commit_finalize, commit_finalize_and_undelegate: None
    w.put(&0u64.to_le_bytes()); // standalone_actions: empty
    let len = w.at;
    Ok((out, len))
}

pub const MAX_ACTION_ACCOUNTS: usize = 12;
/// Equinox ships 16; the kit allows 64 so an action can carry a few
/// integers or a key besides its opcode.
pub const MAX_ACTION_DATA: usize = 64;
pub const ACTION_COMMIT_DATA_MAX: usize = 4
    + 1
    + 4
    + 8
    + 1
    + 8
    + (1 + 8 + MAX_ACTION_DATA + 4 + 1 + 32 + 8 + MAX_ACTION_ACCOUNTS * 33)
    + 3
    + 8;

/// `ScheduleIntentBundle` with `commit: Some(WithBaseActions {
/// committed_accounts: [3], base_actions: [BaseActionArgs { args:
/// ActionArgs { escrow_index, data }, compute_units, escrow_authority: 0,
/// destination_program, accounts }] })`.
pub fn encode_commit_with_action(
    destination: &Address,
    action_data: &[u8],
    action_accounts: &[(&Address, bool)],
    out: &mut [u8; ACTION_COMMIT_DATA_MAX],
) -> Result<usize, ProgramError> {
    if action_data.len() > MAX_ACTION_DATA || action_accounts.len() > MAX_ACTION_ACCOUNTS {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    out.fill(0);
    let mut w = Writer { out, at: 0 };
    w.put(&SCHEDULE_INTENT_BUNDLE.to_le_bytes());
    w.put(&[1]); // commit: Some
    w.put(&1u32.to_le_bytes()); // CommitTypeArgs::WithBaseActions
    w.put(&1u64.to_le_bytes());
    w.put(&[3]); // committed account index
    w.put(&1u64.to_le_bytes()); // one base action
    w.action(destination, action_data, action_accounts);
    w.put(&[0, 0, 0]); // the three other intents: None
    w.put(&0u64.to_le_bytes()); // standalone_actions: empty
    Ok(w.at)
}

pub const UNDELEGATE_ACTION_DATA_MAX: usize = 4
    + 2
    + 4
    + 8
    + 1
    + 4
    + 8
    + (1 + 8 + MAX_ACTION_DATA + 4 + 1 + 32 + 8 + MAX_ACTION_ACCOUNTS * 33)
    + 2
    + 8;

/// `ScheduleIntentBundle` with `commit_and_undelegate:
/// Some(CommitAndUndelegateArgs { commit_type: Standalone([3]),
/// undelegate_type: WithBaseActions { base_actions: [BaseActionArgs { .. }]
/// } })`: the action of [`encode_commit_with_action`], attached to the
/// undelegation instead of the commit.
pub fn encode_commit_and_undelegate_with_action(
    destination: &Address,
    action_data: &[u8],
    action_accounts: &[(&Address, bool)],
    out: &mut [u8; UNDELEGATE_ACTION_DATA_MAX],
) -> Result<usize, ProgramError> {
    if action_data.len() > MAX_ACTION_DATA || action_accounts.len() > MAX_ACTION_ACCOUNTS {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    out.fill(0);
    let mut w = Writer { out, at: 0 };
    w.put(&SCHEDULE_INTENT_BUNDLE.to_le_bytes());
    w.put(&[0, 1]); // commit: None, commit_and_undelegate: Some
    w.put(&0u32.to_le_bytes()); // CommitTypeArgs::Standalone
    w.put(&1u64.to_le_bytes());
    w.put(&[3]); // committed account index
    w.put(&1u32.to_le_bytes()); // UndelegateTypeArgs::WithBaseActions
    w.put(&1u64.to_le_bytes()); // one base action
    w.action(destination, action_data, action_accounts);
    w.put(&[0, 0]); // commit_finalize, commit_finalize_and_undelegate: None
    w.put(&0u64.to_le_bytes()); // standalone_actions: empty
    Ok(w.at)
}

struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Writer<'_> {
    fn put(&mut self, bytes: &[u8]) {
        self.out[self.at..self.at + bytes.len()].copy_from_slice(bytes);
        self.at += bytes.len();
    }

    /// One `BaseActionArgs`: the payer's escrow pays, no account signs.
    fn action(&mut self, destination: &Address, data: &[u8], accounts: &[(&Address, bool)]) {
        self.put(&[ACTION_ESCROW_INDEX]);
        self.put(&(data.len() as u64).to_le_bytes());
        self.put(data);
        self.put(&ACTION_COMPUTE_UNITS.to_le_bytes());
        self.put(&[0]); // escrow_authority: the payer
        self.put(destination.as_ref());
        self.put(&(accounts.len() as u64).to_le_bytes());
        for (address, writable) in accounts {
            self.put(address.as_ref());
            self.put(&[*writable as u8]);
        }
    }
}

/// `CreateEphemeralAccount { data_len }`: a rollup-only account owned by the
/// calling program, rent `(len + 60) * 32` lamports taken from `sponsor`.
pub fn encode_create_ephemeral(data_len: u32) -> [u8; 8] {
    let mut data = [0u8; 8];
    data[0..4].copy_from_slice(&CREATE_EPHEMERAL_ACCOUNT.to_le_bytes());
    data[4..8].copy_from_slice(&data_len.to_le_bytes());
    data
}

/// Lamports the sponsor pays for an ephemeral account of `data_len` bytes.
pub const fn ephemeral_rent(data_len: usize) -> u64 {
    ((data_len + 60) * 32) as u64
}

/// What makes the address of an account the rollup creates unguessable: 8
/// bytes the creator picks at random for each creating transaction, the
/// last seed of the account (or the tail of a crank's seed,
/// `per::crank::nonce_seed`), written into the account's parent in that
/// same transaction. See "Addresses nobody can block" in the README.
pub type Nonce = [u8; 8];

/// Reads a creator's [`Nonce`] from instruction data. All zeros is refused
/// (`InvalidValue`), so a parent can keep zeros for "not made yet".
pub fn read_nonce(data: &mut crate::Reader) -> Result<Nonce, ProgramError> {
    let nonce = data.array::<8>()?;
    if nonce == [0; 8] {
        return Err(Error::InvalidValue.into());
    }
    Ok(nonce)
}

/// Refuses (`AddressTaken`) an address someone funded: a system account
/// holding lamports and no data, which is all a stranger can make at a
/// program's address, by sending lamports to it on Solana. The rollup
/// shows such an address that way, and the Magic, Hydra and permission
/// programs then refuse to create an account there ("invalid account data
/// for instruction", `scripts/spike-squat.mjs`); the caller sends again
/// with a fresh nonce. An account that already exists is left for the
/// creating program to refuse. [`create_ephemeral`], `per::crank` and
/// `per::acl` call it first.
pub fn require_free(account: &AccountView) -> ProgramResult {
    if account.owned_by(&pinocchio_system::ID) && account.data_len() == 0 && account.lamports() != 0
    {
        return Err(Error::AddressTaken.into());
    }
    Ok(())
}

/// Creates a rollup-only account. Both the sponsor and the new account are
/// PDAs and sign with seeds; the account never reaches mainnet and cannot
/// be committed. Refuses an address that is not free ([`require_free`]):
/// give an account the rollup creates a [`Nonce`] among its seeds, or
/// anyone can block it for good by funding its address on Solana first.
///
/// `magic_program` is not an account of the call itself, but the runtime
/// only lets a program call another whose account the instruction carries,
/// so it is asked for here.
pub fn create_ephemeral(
    sponsor: &AccountView,
    account: &AccountView,
    vault: &AccountView,
    magic_program: &AccountView,
    data_len: u32,
    signers: &[Signer],
) -> ProgramResult {
    if *vault.address() != EPHEMERAL_VAULT_ID || *magic_program.address() != MAGIC_PROGRAM_ID {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    require_free(account)?;
    let data = encode_create_ephemeral(data_len);
    let metas = [
        InstructionAccount::writable_signer(sponsor.address()),
        InstructionAccount::writable_signer(account.address()),
        InstructionAccount::writable(vault.address()),
    ];
    invoke_signed(
        &InstructionView {
            program_id: &MAGIC_PROGRAM_ID,
            accounts: &metas,
            data: &data,
        },
        &[sponsor, account, vault],
        signers,
    )
}

pub fn encode_close_ephemeral() -> [u8; 4] {
    CLOSE_EPHEMERAL_ACCOUNT.to_le_bytes()
}

/// Closes an ephemeral account of this program; the magic program refunds
/// its rent from the vault to `sponsor`, which must sign. `magic_program`
/// as in [`create_ephemeral`].
pub fn close_ephemeral(
    sponsor: &AccountView,
    account: &AccountView,
    vault: &AccountView,
    magic_program: &AccountView,
    sponsor_signer: &Signer,
) -> ProgramResult {
    if *vault.address() != EPHEMERAL_VAULT_ID || *magic_program.address() != MAGIC_PROGRAM_ID {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let data = encode_close_ephemeral();
    let metas = [
        InstructionAccount::writable_signer(sponsor.address()),
        InstructionAccount::writable(account.address()),
        InstructionAccount::writable(vault.address()),
    ];
    invoke_signed(
        &InstructionView {
            program_id: &MAGIC_PROGRAM_ID,
            accounts: &metas,
            data: &data,
        },
        &[sponsor, account, vault],
        core::slice::from_ref(sponsor_signer),
    )
}

/// The delegation program's undelegate callback: `[account (w), buffer (s),
/// payer (s,w), system_program]`, data `EXTERNAL_UNDELEGATE_DISCRIMINATOR ||
/// borsh(Vec<Vec<u8>>)` with the account's seeds. Route to it before opcode
/// dispatch:
///
/// ```ignore
/// if data.starts_with(&magicblock::EXTERNAL_UNDELEGATE_DISCRIMINATOR) {
///     return magicblock::external_undelegate(program_id, accounts, data);
/// }
/// ```
///
/// Recreates the account as this program's, with the committed bytes from
/// the buffer. Only the delegation program can sign for its
/// `["undelegate-buffer", account]` PDA, so only it can make this call, and
/// the seeds must derive the account under this program.
pub fn external_undelegate(
    program_id: &Address,
    accounts: &[AccountView],
    data: &[u8],
) -> ProgramResult {
    let [account, buffer, payer, system, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let (expected_buffer, _) = Address::find_program_address(
        &[UNDELEGATE_BUFFER_TAG, account.address().as_ref()],
        &DELEGATION_PROGRAM_ID,
    );
    if !buffer.is_signer()
        || *buffer.address() != expected_buffer
        || !payer.is_signer()
        || *system.address() != pinocchio_system::ID
        || account.owned_by(program_id)
    {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let mut seeds: [&[u8]; MAX_SEEDS] = [&[]; MAX_SEEDS];
    let count = parse_seeds(data.get(8..).ok_or(Error::InvalidInstruction)?, &mut seeds)?;
    let seeds = &seeds[..count];
    let (address, bump) = Address::find_program_address(seeds, program_id);
    if address != *account.address() {
        return Err(Error::MagicBlockInvalidAccount.into());
    }
    let bump = [bump];
    let empty: &[u8] = &[];
    let mut signer_seeds = [empty; MAX_SEEDS + 1];
    for (slot, seed) in signer_seeds
        .iter_mut()
        .zip(seeds.iter().copied().chain(core::iter::once(&bump[..])))
    {
        *slot = seed;
    }
    let signer_seeds = signer_seeds.map(Seed::from);
    create_pda(
        payer,
        account,
        buffer.data_len(),
        program_id,
        &[Signer::from(&signer_seeds[..=count])],
    )?;
    bytes_mut(account).copy_from_slice(bytes(buffer));
    Ok(())
}

/// Borsh `Vec<Vec<u8>>` of at most 4 seeds of at most 32 bytes.
pub fn parse_seeds<'a>(
    payload: &'a [u8],
    out: &mut [&'a [u8]; MAX_SEEDS],
) -> Result<usize, ProgramError> {
    let bad = || ProgramError::from(Error::MagicBlockInvalidAccount);
    let read_u32 = |at: usize| -> Result<usize, ProgramError> {
        Ok(u32::from_le_bytes(
            payload
                .get(at..at + 4)
                .ok_or_else(bad)?
                .try_into()
                .map_err(|_| bad())?,
        ) as usize)
    };
    let count = read_u32(0)?;
    if count == 0 || count > out.len() {
        return Err(bad());
    }
    let mut at = 4;
    for slot in out.iter_mut().take(count) {
        let len = read_u32(at)?;
        if len > MAX_SEED_LEN {
            return Err(bad());
        }
        *slot = payload.get(at + 4..at + 4 + len).ok_or_else(bad)?;
        at += 4 + len;
    }
    if at != payload.len() {
        return Err(bad());
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonce_is_eight_bytes_and_never_all_zeros() {
        let mut data = crate::Reader(&[1, 0, 0, 0, 0, 0, 0, 0, 9]);
        assert_eq!(read_nonce(&mut data).unwrap(), [1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(data.0, &[9]);
        let zero: ProgramError = Error::InvalidValue.into();
        assert_eq!(read_nonce(&mut crate::Reader(&[0; 8])).unwrap_err(), zero);
        let short: ProgramError = Error::InvalidInstruction.into();
        assert_eq!(read_nonce(&mut crate::Reader(&[1; 7])).unwrap_err(), short);
    }
}
