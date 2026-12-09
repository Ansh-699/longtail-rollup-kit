//! Test stand-in for the MagicBlock delegation program, loaded at
//! `DELeGGvXpWV2fqJUhqcF5ZSYMS4JTLjteaAMARRSaeSh` by
//! `rollup_kit_test::Env::load_mock_delegation_program` when the real
//! binary is not at hand, and to drive the undelegate callback, which the
//! real program only makes after a validator commit. It is NOT the
//! delegation program.
//!
//! * `Delegate` (discriminator 0, the real wire format): checks the signers,
//!   that the account was handed to this program, that the seeds in the
//!   arguments derive the account under the owner program and that the
//!   buffer is the owner program's `["buffer", account]` PDA, then restores
//!   the account's data from the buffer. No delegation record or metadata
//!   is written and nothing is charged.
//! * `Undelegate` (discriminator `u64::MAX`, test only): `[account (w),
//!   buffer (w), payer (s,w), owner_program, system_program]`, data: the
//!   account's seeds as borsh `Vec<Vec<u8>>`. Moves the delegated account's
//!   bytes into this program's `["undelegate-buffer", account]` PDA, closes
//!   the account, calls the owner program's undelegate callback with the
//!   buffer as signer, and requires the account back under the owner
//!   program with the same bytes.
#![cfg_attr(target_os = "solana", no_std)]
// `AccountView` is `Copy` only when another crate in the build turns on
// pinocchio's `copy` feature.
#![allow(clippy::clone_on_copy)]

use pinocchio::{
    cpi::{invoke_signed, Signer},
    error::ProgramError,
    instruction::{InstructionAccount, InstructionView},
    AccountView, Address, ProgramResult,
};
use rollup_kit::{
    account::{bytes, bytes_mut, close_account, create_pda},
    magicblock::{
        parse_seeds, DELEGATE_BUFFER_TAG, EXTERNAL_UNDELEGATE_DISCRIMINATOR, MAX_SEEDS,
        MAX_SEEDS_PAYLOAD, UNDELEGATE_BUFFER_TAG,
    },
    pinocchio_system, seeds,
};

pinocchio::program_entrypoint!(process_instruction, 16);
pinocchio::no_allocator!();
pinocchio::nostd_panic_handler!();

const DELEGATE: u64 = 0;
const MOCK_UNDELEGATE: u64 = u64::MAX;

fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let accounts: &[AccountView] = accounts;
    let (disc, args) = data
        .split_first_chunk::<8>()
        .ok_or(ProgramError::InvalidInstructionData)?;
    match u64::from_le_bytes(*disc) {
        DELEGATE => delegate(program_id, accounts, args),
        MOCK_UNDELEGATE => undelegate(program_id, accounts, args),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}

/// `[payer (s,w), account (s,w), owner_program, buffer (w), record (w),
/// metadata (w), system_program]`, args `borsh(DelegateArgs {
/// commit_frequency_ms u32, seeds Vec<Vec<u8>>, validator Option<[u8; 32]> })`.
fn delegate(program_id: &Address, accounts: &[AccountView], args: &[u8]) -> ProgramResult {
    let [payer, account, owner_program, buffer, _record, _metadata, _system, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !payer.is_signer() || !account.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !account.owned_by(program_id) || !buffer.owned_by(owner_program.address()) {
        return Err(ProgramError::InvalidAccountOwner);
    }
    // The validator is the last field: `0`, or `1` and 32 bytes.
    let tail = match args.len().checked_sub(33).map(|at| args[at]) {
        Some(1) => 33,
        _ if args.last() == Some(&0) => 1,
        _ => return Err(ProgramError::InvalidInstructionData),
    };
    let payload = args
        .get(4..args.len() - tail)
        .ok_or(ProgramError::InvalidInstructionData)?;
    let mut parsed: [&[u8]; MAX_SEEDS] = [&[]; MAX_SEEDS];
    let count = parse_seeds(payload, &mut parsed)?;
    let (derived, _) = Address::find_program_address(&parsed[..count], owner_program.address());
    let (buffer_address, _) = Address::find_program_address(
        &[DELEGATE_BUFFER_TAG, account.address().as_ref()],
        owner_program.address(),
    );
    if derived != *account.address() || buffer_address != *buffer.address() {
        return Err(ProgramError::InvalidSeeds);
    }
    if buffer.data_len() != account.data_len() {
        return Err(ProgramError::InvalidAccountData);
    }
    bytes_mut(account).copy_from_slice(bytes(buffer));
    Ok(())
}

fn undelegate(
    program_id: &Address,
    accounts: &[AccountView],
    seeds_payload: &[u8],
) -> ProgramResult {
    let [account, buffer, payer, owner_program, system, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !payer.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !account.owned_by(program_id) {
        return Err(ProgramError::InvalidAccountOwner);
    }
    if seeds_payload.len() > MAX_SEEDS_PAYLOAD {
        return Err(ProgramError::InvalidInstructionData);
    }
    let (buffer_address, bump) = Address::find_program_address(
        &[UNDELEGATE_BUFFER_TAG, account.address().as_ref()],
        program_id,
    );
    if buffer_address != *buffer.address() {
        return Err(ProgramError::InvalidSeeds);
    }
    let bump = [bump];
    let buffer_seeds = seeds!(UNDELEGATE_BUFFER_TAG, account.address().as_ref(), &bump);
    let buffer_signer = Signer::from(&buffer_seeds);
    create_pda(
        payer,
        buffer,
        account.data_len(),
        program_id,
        core::slice::from_ref(&buffer_signer),
    )?;
    bytes_mut(buffer).copy_from_slice(bytes(account));

    // Close the delegated account: its lamports go to the payer, who pays
    // for the account again inside the callback.
    bytes_mut(account).fill(0);
    let (mut closing, mut funded) = (account.clone(), payer.clone());
    funded.set_lamports(
        payer
            .lamports()
            .checked_add(account.lamports())
            .ok_or(ProgramError::ArithmeticOverflow)?,
    );
    closing.set_lamports(0);
    // SAFETY: nothing borrows the account's data; shrinking `data_len` to
    // zero is how a program deallocates an account it owns.
    unsafe { (*closing.account_mut_ptr()).data_len = 0 };
    unsafe { closing.assign(&pinocchio_system::ID) };

    let mut data = [0u8; 8 + MAX_SEEDS_PAYLOAD];
    data[..8].copy_from_slice(&EXTERNAL_UNDELEGATE_DISCRIMINATOR);
    data[8..8 + seeds_payload.len()].copy_from_slice(seeds_payload);
    let metas = [
        InstructionAccount::writable(account.address()),
        InstructionAccount::readonly_signer(buffer.address()),
        InstructionAccount::writable_signer(payer.address()),
        InstructionAccount::readonly(system.address()),
    ];
    invoke_signed(
        &InstructionView {
            program_id: owner_program.address(),
            accounts: &metas,
            data: &data[..8 + seeds_payload.len()],
        },
        &[account, buffer, payer, system],
        core::slice::from_ref(&buffer_signer),
    )?;

    if !account.owned_by(owner_program.address()) || bytes(account) != bytes(buffer) {
        return Err(ProgramError::InvalidAccountData);
    }
    bytes_mut(buffer).fill(0);
    close_account(buffer, payer)
}
