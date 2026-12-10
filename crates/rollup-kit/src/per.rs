//! Private rollup permissions, Hydra cranks, VRF and ephemeral token
//! accounts, through the official `ephemeral-rollups-pinocchio` 0.18.2.
//! Behind the `per` cargo feature.
//!
//! Unlike [`crate::magicblock`], nothing here is hand-encoded: these are
//! re-exports of the official builders plus a few helpers that say what a
//! product means by them. None of it has run against the real programs.
//!
//! What switching the feature on does to a program:
//!
//! * Cargo unifies features, so pinocchio's `alloc` and `account-resize`
//!   are on for the whole build, kit included. The kit uses neither.
//! * The official crate declares `extern crate alloc`, so the program must
//!   name a global allocator. `pinocchio::no_allocator!()` does, and
//!   panics if anything allocates. The calls re-exported here build their
//!   instruction data on the stack; `examples/sealed` runs each of them
//!   under `no_allocator!()` in LiteSVM to show it.
//! * Every helper takes the account of the program it calls, although that
//!   account is not part of the call: the runtime refuses a CPI to a
//!   program the instruction does not carry.

use pinocchio::{cpi::Signer, AccountView, Address, ProgramResult};

use crate::{magicblock, Error};

pub use ephemeral_rollups_pinocchio as sdk;
pub use sdk::{spl, vrf};

/// Access control of the private rollup (the permission program).
pub mod acl {
    use super::*;

    // `UpdateEphemeralPermission` and `CloseEphemeralPermission` are
    // re-exported as they are: which account belongs in their `authority`
    // slot when the permissioned account signs is not documented, so the
    // kit wraps neither.
    pub use sdk::acl::{
        data_buffer_size, permission_pda_from_permissioned_account, CloseEphemeralPermission,
        CreateEphemeralPermission, EphemeralMembersArgs, EphemeralPermission, Member, MemberFlags,
        UpdateEphemeralPermission, PERMISSION_PROGRAM_ID,
    };

    fn check(
        vault: &AccountView,
        magic: &AccountView,
        permission_program: &AccountView,
    ) -> ProgramResult {
        if *vault.address() != magicblock::EPHEMERAL_VAULT_ID
            || *magic.address() != magicblock::MAGIC_PROGRAM_ID
            || *permission_program.address() != PERMISSION_PROGRAM_ID
        {
            return Err(Error::MagicBlockInvalidAccount.into());
        }
        Ok(())
    }

    /// Seals `account`: creates its ephemeral permission as private with an
    /// empty member list, so no wallet can read the account through the
    /// private rollup and only the owning program's instructions touch it.
    ///
    /// `account` is a PDA of the calling program and signs with its seeds;
    /// `payer` pays the permission's ephemeral rent and signs too (pass both
    /// signers when the payer is a PDA). `permission` is
    /// [`permission_pda_from_permissioned_account`]`(account)`.
    pub fn seal(
        account: &AccountView,
        permission: &AccountView,
        payer: &AccountView,
        vault: &AccountView,
        magic_program: &AccountView,
        permission_program: &AccountView,
        signers: &[Signer],
    ) -> ProgramResult {
        set_members(
            account,
            permission,
            payer,
            vault,
            magic_program,
            permission_program,
            true,
            &[],
            signers,
        )
    }

    /// Creates the ephemeral permission of `account` with an explicit member
    /// list: `private` hides the account from everyone but `members`.
    /// At most [`MAX_MEMBERS`] members.
    #[allow(clippy::too_many_arguments)]
    pub fn set_members(
        account: &AccountView,
        permission: &AccountView,
        payer: &AccountView,
        vault: &AccountView,
        magic_program: &AccountView,
        permission_program: &AccountView,
        private: bool,
        members: &[Member],
        signers: &[Signer],
    ) -> ProgramResult {
        check(vault, magic_program, permission_program)?;
        if members.len() > MAX_MEMBERS {
            return Err(Error::MagicBlockInvalidAccount.into());
        }
        CreateEphemeralPermission {
            permissioned_account: account,
            permission,
            payer,
            vault,
            magic_program,
            permission_program,
            args: EphemeralMembersArgs {
                is_private: private,
                members,
            },
        }
        .invoke_signed::<{ data_buffer_size(MAX_MEMBERS) }>(signers)
    }

    /// The most members the kit's helpers put in one permission.
    pub const MAX_MEMBERS: usize = 8;
}

/// Hydra cranks: instructions the rollup runs on a schedule, unattended.
pub mod crank {
    use super::*;
    use pinocchio::{
        error::ProgramError,
        sysvars::{clock::Clock, Sysvar},
    };

    pub use hydra_api::ephemeral::ID as HYDRA_EPHEMERAL_PROGRAM_ID;
    pub use hydra_api::instruction::{SchedMeta, ScheduledIx};
    pub use sdk::crank::hydra::{
        base, ephemeral, find_base_crank_pda, find_ephemeral_crank_pda, hydra_crank_caller,
        require_hydra_crank, CreateArgs,
    };

    /// Room for one scheduled instruction with 16 accounts and 64 bytes of
    /// data.
    pub const SCHEDULE_DATA_MAX: usize = 1 + 100 + 35 + 16 * 33 + 64;

    /// Schedules one instruction to run in the rollup every `interval_slots`
    /// slots (50 ms each), forever, the first run one interval from now. The
    /// crank is the ephemeral account [`find_ephemeral_crank_pda`]`(sponsor,
    /// seed)`, paid for by `sponsor`, which signs. `authority` may cancel
    /// it; all zeros means nobody can.
    ///
    /// A scheduled instruction carries no signers. It proves who called it
    /// with [`require_hydra_crank`] and the instructions sysvar, and must
    /// not list the crank or the cranker among its own accounts.
    ///
    /// Hydra runs a crank once the rollup's slot reaches its next run and
    /// moves the next run on by the interval after each run that succeeds,
    /// so a crank whose first run is due at an earlier slot runs once a slot
    /// until it catches up. Before round 4 these helpers sent start slot 0:
    /// a crank made at slot S ran about S / interval times back to back
    /// (on the local rollup a 20-slot crank made near slot 176 ran at 177,
    /// 178, ... 186, then 200), which on a devnet rollup at slot millions
    /// is hundreds of thousands of runs. [`schedule_at`] takes an explicit
    /// first run.
    #[allow(clippy::too_many_arguments)]
    pub fn schedule(
        sponsor: &AccountView,
        crank: &AccountView,
        vault: &AccountView,
        magic_program: &AccountView,
        hydra_program: &AccountView,
        seed: [u8; 32],
        authority: [u8; 32],
        interval_slots: u64,
        instruction: ScheduledIx,
        signers: &[Signer],
    ) -> ProgramResult {
        // On the wire, zero runs left means forever.
        create(
            sponsor,
            crank,
            vault,
            magic_program,
            hydra_program,
            seed,
            authority,
            one_interval_from_now(interval_slots)?,
            interval_slots,
            0,
            instruction,
            signers,
        )
    }

    /// [`schedule`] for a crank that stops by itself: the instruction runs
    /// `runs` times, `interval_slots` apart, the first one interval from
    /// now, and never again. Zero runs is refused, because Hydra would read
    /// it as forever.
    #[allow(clippy::too_many_arguments)]
    pub fn schedule_runs(
        sponsor: &AccountView,
        crank: &AccountView,
        vault: &AccountView,
        magic_program: &AccountView,
        hydra_program: &AccountView,
        seed: [u8; 32],
        authority: [u8; 32],
        interval_slots: u64,
        runs: u64,
        instruction: ScheduledIx,
        signers: &[Signer],
    ) -> ProgramResult {
        if runs == 0 {
            return Err(Error::InvalidValue.into());
        }
        create(
            sponsor,
            crank,
            vault,
            magic_program,
            hydra_program,
            seed,
            authority,
            one_interval_from_now(interval_slots)?,
            interval_slots,
            runs,
            instruction,
            signers,
        )
    }

    /// [`schedule`] with the first run at `start_slot` (a rollup slot) and
    /// `remaining` runs, zero meaning forever. A start slot in the past is
    /// refused: Hydra would run the crank once a slot until it caught up.
    #[allow(clippy::too_many_arguments)]
    pub fn schedule_at(
        sponsor: &AccountView,
        crank: &AccountView,
        vault: &AccountView,
        magic_program: &AccountView,
        hydra_program: &AccountView,
        seed: [u8; 32],
        authority: [u8; 32],
        start_slot: u64,
        interval_slots: u64,
        remaining: u64,
        instruction: ScheduledIx,
        signers: &[Signer],
    ) -> ProgramResult {
        if start_slot < Clock::get()?.slot {
            return Err(Error::InvalidValue.into());
        }
        create(
            sponsor,
            crank,
            vault,
            magic_program,
            hydra_program,
            seed,
            authority,
            start_slot,
            interval_slots,
            remaining,
            instruction,
            signers,
        )
    }

    fn one_interval_from_now(interval_slots: u64) -> Result<u64, ProgramError> {
        Clock::get()?
            .slot
            .checked_add(interval_slots)
            .ok_or_else(|| Error::ArithmeticOverflow.into())
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        sponsor: &AccountView,
        crank: &AccountView,
        vault: &AccountView,
        magic_program: &AccountView,
        hydra_program: &AccountView,
        seed: [u8; 32],
        authority: [u8; 32],
        start_slot: u64,
        interval_slots: u64,
        remaining: u64,
        instruction: ScheduledIx,
        signers: &[Signer],
    ) -> ProgramResult {
        let (expected, _) = find_ephemeral_crank_pda(sponsor.address().as_array(), &seed);
        if *vault.address() != magicblock::EPHEMERAL_VAULT_ID
            || *magic_program.address() != magicblock::MAGIC_PROGRAM_ID
            || *hydra_program.address() != HYDRA_EPHEMERAL_PROGRAM_ID
            || *crank.address() != expected
        {
            return Err(Error::MagicBlockInvalidAccount.into());
        }
        ephemeral::create::<SCHEDULE_DATA_MAX>(
            sponsor,
            crank,
            vault,
            magic_program,
            &CreateArgs {
                seed,
                authority,
                start_slot,
                interval_slots,
                remaining,
                priority_tip: 0,
                cu_limit: 0,
                scheduled: &[instruction],
            },
            signers,
        )
    }

    /// The address of the crank [`schedule`] creates for `sponsor` and `seed`.
    pub fn crank_address(sponsor: &Address, seed: &[u8; 32]) -> Address {
        find_ephemeral_crank_pda(sponsor.as_array(), seed).0
    }
}
