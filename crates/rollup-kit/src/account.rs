//! Fixed account layouts. Every account starts with an 8-byte discriminator,
//! a version byte and its canonical PDA bump, so `load` can check type,
//! version and address (via `derive_address` with the stored bump) on every use.
//!
//! Keep all fields at most 8-byte aligned and pad every struct by hand, so
//! the layout is identical on the host and on SBF and needs no packing.

use core::mem::{align_of, size_of};

use pinocchio::{
    cpi::Signer,
    error::ProgramError,
    sysvars::{clock::Clock, rent::Rent, Sysvar},
    AccountView, Address, ProgramResult,
};
use pinocchio_system::instructions::{Allocate, Assign, CreateAccount, Transfer};

use crate::{magicblock::DELEGATION_PROGRAM_ID, Error};

/// A program account with the common header.
///
/// # Safety
/// Implementors are `repr(C)`, contain only integer or byte-array fields,
/// have no implicit padding, start with `disc: [u8; 8], version: u8, bump: u8`,
/// and are valid for every bit pattern.
pub unsafe trait Layout: Copy {
    const DISC: [u8; 8];
    const VERSION: u8 = 1;
    /// Account size. Override it for an account that carries a tail after
    /// the header struct (a page of nodes, a ring of events).
    const LEN: usize = size_of::<Self>();
}

/// Reads the account's bytes. Accounts are distinct PDAs (checked by the
/// caller), so handing out one mutable view per account cannot alias.
#[allow(clippy::mut_from_ref)]
pub fn bytes_mut(view: &AccountView) -> &mut [u8] {
    unsafe { core::slice::from_raw_parts_mut(view.data_ptr() as *mut u8, view.data_len()) }
}

pub fn bytes(view: &AccountView) -> &[u8] {
    unsafe { core::slice::from_raw_parts(view.data_ptr(), view.data_len()) }
}

/// Casts a type-checked byte prefix. Fails on wrong length, discriminator,
/// version or alignment.
pub fn cast<T: Layout>(data: &[u8]) -> Result<&T, ProgramError> {
    if data.len() < T::LEN
        || data[0..8] != T::DISC
        || data[8] != T::VERSION
        || !(data.as_ptr() as usize).is_multiple_of(align_of::<T>())
    {
        return Err(Error::InvalidAccount.into());
    }
    Ok(unsafe { &*(data.as_ptr() as *const T) })
}

pub fn cast_mut<T: Layout>(data: &mut [u8]) -> Result<&mut T, ProgramError> {
    cast::<T>(data)?;
    Ok(unsafe { &mut *(data.as_mut_ptr() as *mut T) })
}

/// Checks `view` is the PDA of `seeds` using the bump stored at byte 9.
pub fn check_pda<const N: usize>(
    view: &AccountView,
    seeds: &[&[u8]; N],
    program_id: &Address,
) -> Result<(), ProgramError> {
    let data = bytes(view);
    if data.len() < 10 {
        return Err(Error::InvalidAccount.into());
    }
    if Address::derive_address(seeds, Some(data[9]), program_id) != *view.address() {
        return Err(Error::InvalidAccount.into());
    }
    Ok(())
}

/// Loads a program account for writing: owned by this program, right type,
/// canonical PDA, writable.
#[allow(clippy::mut_from_ref)]
pub fn load_mut<'a, T: Layout, const N: usize>(
    view: &'a AccountView,
    seeds: &[&[u8]; N],
    program_id: &Address,
) -> Result<&'a mut T, ProgramError> {
    if !view.owned_by(program_id) || !view.is_writable() {
        return Err(Error::InvalidAccount.into());
    }
    let account = cast_mut::<T>(bytes_mut(view))?;
    check_pda(view, seeds, program_id)?;
    Ok(account)
}

/// Loads a program account for reading. `delegated_ok` also accepts the
/// mainnet copy of a delegated account, owned by the delegation program:
/// that copy holds the last committed state.
pub fn load<'a, T: Layout, const N: usize>(
    view: &'a AccountView,
    seeds: &[&[u8]; N],
    program_id: &Address,
    delegated_ok: bool,
) -> Result<&'a T, ProgramError> {
    if !(view.owned_by(program_id) || (delegated_ok && view.owned_by(&DELEGATION_PROGRAM_ID))) {
        return Err(Error::InvalidAccount.into());
    }
    let account = cast::<T>(bytes(view))?;
    check_pda(view, seeds, program_id)?;
    Ok(account)
}

/// Creates a program-owned PDA of `space` bytes. An address someone
/// pre-funded to block creation is still taken over: transfer the shortfall,
/// allocate and assign, each signed by the PDA.
pub fn create_pda(
    payer: &AccountView,
    account: &AccountView,
    space: usize,
    program_id: &Address,
    signer: &[Signer],
) -> ProgramResult {
    if !account.owned_by(&pinocchio_system::ID) || account.data_len() != 0 {
        return Err(Error::AlreadyInitialized.into());
    }
    let rent = Rent::get()?.try_minimum_balance(space)?;
    let current = account.lamports();
    if current == 0 {
        return CreateAccount {
            from: payer,
            to: account,
            lamports: rent,
            space: space as u64,
            owner: program_id,
        }
        .invoke_signed(signer);
    }
    if rent > current {
        Transfer {
            from: payer,
            to: account,
            lamports: rent - current,
        }
        .invoke()?;
    }
    Allocate {
        account,
        space: space as u64,
    }
    .invoke_signed(signer)?;
    Assign {
        account,
        owner: program_id,
    }
    .invoke_signed(signer)
}

/// Closes a program account: its lamports go to `destination` and its data
/// is dropped.
pub fn close_account(account: &AccountView, destination: &AccountView) -> ProgramResult {
    let (mut account, mut destination) = (account.clone(), destination.clone());
    let lamports = destination
        .lamports()
        .checked_add(account.lamports())
        .ok_or(Error::ArithmeticOverflow)?;
    destination.set_lamports(lamports);
    account.set_lamports(0);
    account.close()
}

/// The cluster's unix time.
pub fn now() -> Result<i64, ProgramError> {
    Ok(Clock::get()?.unix_timestamp)
}

/// `BPFLoaderUpgradeab1e11111111111111111111111`, the loader that deploys
/// and upgrades programs.
pub const UPGRADEABLE_LOADER_ID: Address = Address::new_from_array([
    2, 168, 246, 145, 78, 136, 161, 176, 226, 16, 21, 62, 247, 99, 174, 43, 0, 194, 185, 61, 22,
    193, 36, 210, 192, 83, 122, 16, 4, 128, 0, 0,
]);

/// Bytes of a ProgramData account before the program: the state tag (3,
/// a `u32`), the slot of the last deploy (`u64`) and the upgrade authority
/// (an `Option<Address>`: a tag byte, then the address).
pub const PROGRAM_DATA_METADATA_LEN: usize = 45;

/// The ProgramData account of `program_id`: the PDA of `[program_id]` under
/// the upgradeable loader.
pub fn program_data_address(program_id: &Address) -> Address {
    Address::find_program_address(&[program_id.as_ref()], &UPGRADEABLE_LOADER_ID).0
}

/// Refuses unless `authority` signs and is the upgrade authority of this
/// program, as recorded in its ProgramData account `program_data`.
///
/// For a one-time initialisation that would otherwise accept any signer:
/// between a deploy and its init anyone could init first and own the
/// configuration. Only whoever deployed the program can pass this. A
/// program whose upgrades are disabled (no authority) cannot.
///
/// Refusals: `program_data` not the program's ProgramData account (wrong
/// address, not owned by the loader, not in the ProgramData state) is
/// `InvalidAccount`; `authority` not signing is `MissingRequiredSignature`;
/// another signer, or no upgrade authority at all, is `Unauthorized`.
pub fn require_upgrade_authority(
    program_id: &Address,
    program_data: &AccountView,
    authority: &AccountView,
) -> ProgramResult {
    let data = bytes(program_data);
    if *program_data.address() != program_data_address(program_id)
        || !program_data.owned_by(&UPGRADEABLE_LOADER_ID)
        || data.len() < PROGRAM_DATA_METADATA_LEN
        || data[0..4] != [3, 0, 0, 0]
    {
        return Err(Error::InvalidAccount.into());
    }
    if !authority.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    if data[12] != 1 || data[13..45] != *authority.address().as_ref() {
        return Err(Error::Unauthorized.into());
    }
    Ok(())
}

/// Writes the common header of a freshly created account. Refuses data that
/// already carries a discriminator.
pub fn init_header<T: Layout>(data: &mut [u8], bump: u8) -> Result<&mut T, ProgramError> {
    if data.len() < T::LEN || data[0..8] != [0; 8] {
        return Err(Error::AlreadyInitialized.into());
    }
    data[0..8].copy_from_slice(&T::DISC);
    data[8] = T::VERSION;
    data[9] = bump;
    cast_mut::<T>(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Thing {
        disc: [u8; 8],
        version: u8,
        bump: u8,
        _pad: [u8; 6],
        amount: u64,
    }
    unsafe impl Layout for Thing {
        const DISC: [u8; 8] = *b"KITTHING";
    }

    /// Eight-byte aligned storage, as account data is on chain.
    fn buffer() -> [u64; 4] {
        [0; 4]
    }
    fn as_bytes(words: &mut [u64; 4]) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr() as *mut u8, 32) }
    }

    #[test]
    fn init_header_writes_the_header_once() {
        let mut words = buffer();
        let data = as_bytes(&mut words);
        let thing = init_header::<Thing>(data, 254).unwrap();
        thing.amount = 9;
        assert_eq!((&data[0..8], data[8], data[9]), (&b"KITTHING"[..], 1, 254));
        assert_eq!(cast::<Thing>(data).unwrap().amount, 9);
        let again: ProgramError = Error::AlreadyInitialized.into();
        assert_eq!(init_header::<Thing>(data, 1).err(), Some(again));
    }

    #[test]
    fn cast_refuses_wrong_type_version_length_and_alignment() {
        let mut words = buffer();
        let data = as_bytes(&mut words);
        init_header::<Thing>(data, 1).unwrap();
        assert!(cast::<Thing>(&data[..23]).is_err(), "too short");
        assert!(cast::<Thing>(&data[1..]).is_err(), "misaligned and shifted");
        data[8] = 2;
        assert!(cast::<Thing>(data).is_err(), "wrong version");
        data[8] = 1;
        data[0] = b'X';
        assert!(cast_mut::<Thing>(data).is_err(), "wrong discriminator");
    }

    #[test]
    fn init_header_refuses_a_short_buffer() {
        let mut words = buffer();
        let data = as_bytes(&mut words);
        assert!(init_header::<Thing>(&mut data[..16], 1).is_err());
    }
}
