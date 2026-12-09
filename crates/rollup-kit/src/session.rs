//! Scoped session keys, lifted from Equinox v2 `session.rs` and
//! `trade.rs::authorize`: a key that may do some actions for one owner,
//! expires, and is revoked by the owner at any time.
//!
//! The session account lives on mainnet and is never delegated; the rollup
//! reads it. The program decides what each action bit means and which
//! instructions accept a session at all: anything that moves funds out
//! should check the owner's own signature instead of calling [`authorize`].

use pinocchio::{cpi::Signer, error::ProgramError, AccountView, Address, ProgramResult};

use crate::{
    account::{
        bytes, bytes_mut, cast, close_account, create_pda, init_header, load, load_mut, now, Layout,
    },
    Error, Reader,
};

pub const SESSION_SEED: &[u8] = b"session";

/// PDA `["session", owner, key]`: `key` may do `actions` for `owner` until
/// `expires_at`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Session {
    pub disc: [u8; 8],
    pub version: u8,
    pub bump: u8,
    /// Bit set of the actions granted; the program defines the bits.
    pub actions: u8,
    pub _pad: [u8; 5],
    pub owner: [u8; 32],
    pub key: [u8; 32],
    pub expires_at: i64,
    pub _reserved: [u8; 16],
}

unsafe impl Layout for Session {
    const DISC: [u8; 8] = *b"RKSESSN_";
}

const _: () = assert!(core::mem::size_of::<Session>() == 104);

/// Opens a session (mainnet): `[owner (s,w), session (w), system_program]`,
/// data `key [32], expires_at i64, actions u8`.
///
/// `allowed_actions` is the set of bits this program lets a session hold;
/// `max_seconds` the longest grant one signature can make.
pub fn open(
    program_id: &Address,
    accounts: &[AccountView],
    data: &mut Reader,
    allowed_actions: u8,
    max_seconds: i64,
) -> ProgramResult {
    let [owner, session, _system, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let key = data.key()?;
    let expires_at = data.i64()?;
    let actions = data.u8()?;
    if !owner.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let owner_key = owner.address().to_bytes();
    let now = now()?;
    if key == [0; 32]
        || key == owner_key
        || actions == 0
        || actions & !allowed_actions != 0
        || expires_at <= now
        || expires_at > now.saturating_add(max_seconds)
    {
        return Err(Error::InvalidInstruction.into());
    }
    let (address, bump) =
        Address::find_program_address(&[SESSION_SEED, &owner_key, &key], program_id);
    if *session.address() != address {
        return Err(Error::InvalidAccount.into());
    }
    let b = [bump];
    create_pda(
        owner,
        session,
        Session::LEN,
        program_id,
        &[Signer::from(&crate::seeds!(
            SESSION_SEED,
            &owner_key,
            &key,
            &b
        ))],
    )?;
    let state = init_header::<Session>(bytes_mut(session), bump)?;
    state.owner = owner_key;
    state.key = key;
    state.expires_at = expires_at;
    state.actions = actions;
    Ok(())
}

/// Closes a session (mainnet): `[owner (s,w), session (w)]`. Revokes the key
/// and returns the rent; works before or after expiry.
pub fn close(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [owner, session, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !owner.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let owner_key = owner.address().to_bytes();
    let key = cast::<Session>(bytes(session))?.key;
    // Only the PDA of this owner's signature and the stored key passes.
    load_mut::<Session, 3>(session, &[SESSION_SEED, &owner_key, &key], program_id)?;
    close_account(session, owner)
}

/// Checks who may act on `owner`'s state for `action`: the owner itself, or
/// a live session of the owner for the signer that grants every bit of
/// `action`. Pass the session account when the instruction carries one.
pub fn authorize(
    program_id: &Address,
    signer: &AccountView,
    owner: &[u8; 32],
    session: Option<&AccountView>,
    action: u8,
) -> ProgramResult {
    if !signer.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let key = signer.address().to_bytes();
    if key == *owner {
        return Ok(());
    }
    let view = session.ok_or(Error::Unauthorized)?;
    // The PDA binds the session to this owner and this signer.
    let session = load::<Session, 3>(view, &[SESSION_SEED, owner, &key], program_id, false)
        .map_err(|_| Error::Unauthorized)?;
    if action == 0 || session.actions & action != action || now()? >= session.expires_at {
        return Err(Error::Unauthorized.into());
    }
    Ok(())
}
