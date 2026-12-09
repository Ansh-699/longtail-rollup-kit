//! Test stand-in for the MagicBlock Magic program, loaded at
//! `Magic11111111111111111111111111111111111111` by
//! `rollup_kit_test::Env::load_mock_magic_program`, and a plain recorder at
//! any other address (`Env::load_recorder`). It is NOT the Magic program:
//! it proves that a CPI reaches it with the right accounts, signers and
//! bytes, nothing about what the rollup does afterwards.
//!
//! * Every call is written to the log (`sol_log_data`): the instruction
//!   data, then 66 bytes per account (address, owner, signer, writable).
//! * At the Magic program's address, `CreateEphemeralAccount` hands over an
//!   account the test staged with `Env::stage_ephemeral`: a zeroed account
//!   of the requested length that this mock owns. It assigns it to the
//!   sponsor's owner, which is the calling program when the sponsor is one
//!   of its own accounts. (The real program creates the account itself and
//!   charges the sponsor; a program at this address cannot reach the System
//!   program through a three account CPI.)
//! * Everything else (`ScheduleIntentBundle`, `CloseEphemeralAccount`, any
//!   call at another address) is only recorded: a closed ephemeral account
//!   stays where it is.
#![cfg_attr(target_os = "solana", no_std)]
// `AccountView` is `Copy` only when another crate in the build turns on
// pinocchio's `copy` feature.
#![allow(clippy::clone_on_copy)]

use pinocchio::{error::ProgramError, AccountView, Address, ProgramResult};
use rollup_kit::magicblock::MAGIC_PROGRAM_ID;

pinocchio::program_entrypoint!(process_instruction, 16);
pinocchio::no_allocator!();
pinocchio::nostd_panic_handler!();

const CREATE_EPHEMERAL_ACCOUNT: u32 = 12;
const MAX_ACCOUNTS: usize = 16;
/// address, owner, signer, writable.
const RECORD: usize = 32 + 32 + 1 + 1;

fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    let accounts: &[AccountView] = accounts;
    let mut seen = [0u8; MAX_ACCOUNTS * RECORD];
    for (record, account) in seen.as_chunks_mut::<RECORD>().0.iter_mut().zip(accounts) {
        record[..32].copy_from_slice(account.address().as_ref());
        record[32..64].copy_from_slice(account.owner().as_ref());
        record[64] = account.is_signer() as u8;
        record[65] = account.is_writable() as u8;
    }
    log(&[data, &seen[..accounts.len().min(MAX_ACCOUNTS) * RECORD]]);

    let tag = data
        .get(..4)
        .and_then(|tag| tag.try_into().ok())
        .map(u32::from_le_bytes);
    if *program_id == MAGIC_PROGRAM_ID && tag == Some(CREATE_EPHEMERAL_ACCOUNT) {
        return create_ephemeral(program_id, accounts, data);
    }
    Ok(())
}

/// `[sponsor (s,w), account (s,w), vault (w)]`, data `tag u32, data_len u32`.
fn create_ephemeral(program_id: &Address, accounts: &[AccountView], data: &[u8]) -> ProgramResult {
    let [sponsor, account, _vault, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let len = data
        .get(4..8)
        .and_then(|len| len.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or(ProgramError::InvalidInstructionData)?;
    if !sponsor.is_signer() || !account.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if !account.owned_by(program_id) {
        // Staged accounts belong to this mock. Anything else either exists
        // already or was never staged.
        return Err(if account.lamports() == 0 {
            ProgramError::UninitializedAccount
        } else {
            ProgramError::AccountAlreadyInitialized
        });
    }
    if account.data_len() != len as usize {
        return Err(ProgramError::InvalidAccountData);
    }
    let mut account = account.clone();
    // SAFETY: the staged account is this program's, writable and zeroed,
    // which is what the runtime asks of an owner change.
    unsafe { account.assign(sponsor.owner()) };
    Ok(())
}

#[cfg(target_os = "solana")]
fn log(fields: &[&[u8]]) {
    unsafe { pinocchio::syscalls::sol_log_data(fields.as_ptr() as *const u8, fields.len() as u64) };
}

#[cfg(not(target_os = "solana"))]
fn log(_fields: &[&[u8]]) {}
