//! Shared on-chain plumbing for Pinocchio programs that keep their state in
//! a MagicBlock ephemeral rollup. Extracted from Equinox v2, where this code
//! runs in production. `no_std`, no allocator.
//!
//! * [`account`]: fixed `repr(C)` layouts, checked loads, PDA creation.
//! * [`reader`]: little-endian instruction data cursor.
//! * [`magicblock`]: hand-encoded delegation, commit and ephemeral-account
//!   calls, byte-checked against the official crates in `tests/encodings.rs`.
//! * [`session`]: scoped session keys.
//! * [`reference`]: a reporter-posted value slot with move and confidence caps.
//! * `per` (cargo feature `per`): private rollup permissions, Hydra cranks,
//!   VRF and ephemeral token accounts through the official crate.
//!
//! The program that uses the kit owns the panic handler, the entrypoint and
//! every account: the kit holds no program id and no state of its own. See
//! `examples/counter` for a complete program.
#![no_std]
// `AccountView` is `Copy` only with pinocchio's `copy` feature, which the
// `per` feature turns on and a plain build does not: `.clone()` works in both.
#![allow(clippy::clone_on_copy)]

#[cfg(test)]
extern crate std;

pub use pinocchio;
pub use pinocchio_system;

pub mod account;
pub mod magicblock;
#[cfg(feature = "per")]
pub mod per;
pub mod reader;
pub mod reference;
pub mod session;

pub use reader::Reader;

use pinocchio::error::ProgramError;

/// `[Seed; N]` for a PDA signer, from byte-slice expressions.
///
/// ```ignore
/// let bump = [state.bump];
/// let seeds = rollup_kit::seeds!(b"user", owner.as_ref(), &bump);
/// let signer = Signer::from(&seeds);
/// ```
#[macro_export]
macro_rules! seeds {
    ($($seed:expr),+ $(,)?) => {
        [$($crate::pinocchio::cpi::Seed::from(AsRef::<[u8]>::as_ref($seed))),+]
    };
}

/// What the kit refuses with. Codes are stable and sit in `0x6B00..=0x6BFF`;
/// a program's own error enum must stay out of that range.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// Instruction data is too short or malformed.
    InvalidInstruction = 0x6B00,
    /// Wrong owner, type, version, length or address, or not writable.
    InvalidAccount = 0x6B01,
    AlreadyInitialized = 0x6B02,
    ArithmeticOverflow = 0x6B03,
    /// The signer is neither the owner nor a live session of the owner
    /// that grants the action.
    Unauthorized = 0x6B04,
    /// A delegation, commit or ephemeral-account input is wrong.
    MagicBlockInvalidAccount = 0x6B05,
    /// A reference value must be positive.
    InvalidValue = 0x6B06,
    ConfidenceTooWide = 0x6B07,
    /// Publish time is not after the previous post, or is in the future.
    StalePost = 0x6B08,
    MoveTooLarge = 0x6B09,
    /// The address of an account the rollup is to create holds lamports, as
    /// one a stranger funded on Solana does: create it at a fresh nonce
    /// ([`magicblock::require_free`]).
    AddressTaken = 0x6B0A,
}

impl From<Error> for ProgramError {
    fn from(error: Error) -> Self {
        ProgramError::Custom(error as u32)
    }
}
