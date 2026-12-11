//! Private rollup permissions, Hydra cranks, VRF and ephemeral token
//! accounts, through the official `ephemeral-rollups-pinocchio` 0.18.2.
//! Behind the `per` cargo feature.
//!
//! Unlike [`crate::magicblock`], almost nothing here is hand-encoded: these
//! are re-exports of the official builders plus a few helpers that say what
//! a product means by them. The exceptions are three ephemeral token calls and
//! two account sizes in [`spl`], where the official crate does not match the
//! program MagicBlock ships; those follow what that program accepted on a
//! local rollup.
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
pub use sdk::vrf;

/// Access control of the private rollup (the permission program).
///
/// The rollup refuses a transaction that lists as writable an account it
/// does not hold (one that is neither delegated nor ephemeral) if that
/// account stays unchanged: `InvalidWritableAccount`, logged as "Immutable
/// account ... has been modified", after the program itself succeeded
/// (Chit's seal listed the permission writable in a circle that never
/// creates it, 1321eee; Broker's close_book sent the sink and the agent
/// writable, d5b960f). So a permission PDA is writable only in the call
/// that creates or changes it, and every other account a rollup
/// instruction does not write is passed read-only.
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
    /// The permission's address follows from `account`'s, so it can be
    /// blocked the way any account the rollup creates can (funding it on
    /// Solana first; refused here with `AddressTaken`) unless `account`'s
    /// address could not be known before this call: an ephemeral account
    /// made at a fresh nonce in the same transaction. A delegated account's
    /// permission is known as soon as the account exists on Solana.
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
        magicblock::require_free(permission)?;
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
///
/// How Hydra's crank runner treated cranks on the local rollup
/// (ephemeral-validator 2.0.3 and its `hydra-cranker`, 10 and 11 Dec 2026;
/// Buffer, Chit, Depthmark and `scripts/spike-cranks.mjs`):
///
/// * A crank runs once the rollup's slot reaches its next run, which starts
///   at its start slot and moves on by the interval after each run that
///   succeeds. [`schedule`](crank::schedule) and
///   [`schedule_runs`](crank::schedule_runs) start one interval after
///   the slot the crank is made in; a 20-slot crank made in slot 60 ran in
///   81, 101, 121, 141 and 161.
/// * A failed run is retried within the next slots (failing triggers are
///   stopped in preflight and never land), and after 10 failures in a row,
///   about 13 s, the runner parks the crank. No un-parking was seen.
/// * So a scheduled instruction that can refuse because it is too early,
///   too soon or the data too old gets parked, and with it every run left.
///   Give the crank a quiet form of the instruction that ends `Ok` with no
///   change when nothing is due, and keep the refusals in the form others
///   send (Buffer's `Sample`, a600d97):
///
/// ```ignore
/// let quiet = data.u8().is_ok_and(|flag| flag == QUIET);   // the crank's form
/// let not_due = |error: Error| if quiet { Ok(()) } else { Err(error.into()) };
/// if now < window_opens { return not_due(Error::OutsideWindow); }
/// ```
///
/// * A cancelled crank's rent goes to its authority, and the rollup refuses
///   a transaction crediting a wallet it does not hold
///   (`InvalidAccountForFee`), so a wallet cannot cancel a crank in the
///   rollup. A crank that should be cancellable has a delegated account of
///   the program (its sponsor or fee payer PDA) as authority, and the
///   program cancels it with [`cancel`](crank::cancel).
/// * A crank's address is `["crank", sponsor, seed]` under Hydra, so a fixed
///   seed lets anyone block it by funding that address on Solana: Hydra
///   then refuses to create it ("invalid account data for instruction",
///   `scripts/spike-squat.mjs`). Put a fresh [`Nonce`](crate::magicblock::Nonce) in the seed with
///   [`nonce_seed`](crank::nonce_seed) for every crank, and keep the crank's
///   address (or the nonce) in the account that runs it. The helpers refuse
///   an address that is not free (`AddressTaken`, `AlreadyInitialized`).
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

    /// A crank seed nobody can guess before the crank exists: `base` (the
    /// program's own seed, a listing's address, ...) with its last 8 bytes
    /// replaced by the creator's `nonce`.
    pub const fn nonce_seed(base: [u8; 32], nonce: &magicblock::Nonce) -> [u8; 32] {
        let mut seed = base;
        let mut i = 0;
        while i < 8 {
            seed[24 + i] = nonce[i];
            i += 1;
        }
        seed
    }

    /// Schedules one instruction to run in the rollup every `interval_slots`
    /// slots (50 ms each), forever, the first run one interval from now. The
    /// crank is the ephemeral account [`find_ephemeral_crank_pda`]`(sponsor,
    /// seed)`, paid for by `sponsor`, which signs. `authority` may cancel
    /// it with [`cancel`]; all zeros means nobody can. In the rollup only a
    /// delegated account can (see the module docs): usually the sponsor.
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
        magicblock::require_free(crank)?;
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

    /// Cancels `crank` before its runs are done, or a forever crank: Hydra
    /// closes it and refunds its rent, `(len + 60) * 32` lamports, to
    /// `authority`, the crank's authority, which signs (pass its seeds when
    /// it is a PDA). In the rollup the authority must be an account the
    /// rollup holds, such as the sponsor PDA: a wallet cannot receive the
    /// refund there. Checks the vault and the Magic and Hydra programs;
    /// Hydra checks the crank and its authority. (Depthmark's runs: exactly
    /// 11,168 lamports back for a 289-byte crank, 10 Dec 2026.)
    pub fn cancel(
        authority: &AccountView,
        crank: &AccountView,
        vault: &AccountView,
        magic_program: &AccountView,
        hydra_program: &AccountView,
        signers: &[Signer],
    ) -> ProgramResult {
        if *vault.address() != magicblock::EPHEMERAL_VAULT_ID
            || *magic_program.address() != magicblock::MAGIC_PROGRAM_ID
            || *hydra_program.address() != HYDRA_EPHEMERAL_PROGRAM_ID
        {
            return Err(Error::MagicBlockInvalidAccount.into());
        }
        ephemeral::cancel(authority, crank, authority, vault, magic_program, signers)
    }

    /// The address of the crank [`schedule`] creates for `sponsor` and `seed`.
    pub fn crank_address(sponsor: &Address, seed: &[u8; 32]) -> Address {
        find_ephemeral_crank_pda(sponsor.as_array(), seed).0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_nonce_replaces_the_tail_of_the_seed() {
            let seed = nonce_seed(
                *b"sealed-tick-00000000000000000000",
                &[1, 2, 3, 4, 5, 6, 7, 8],
            );
            assert_eq!(&seed[..24], b"sealed-tick-000000000000");
            assert_eq!(seed[24..], [1, 2, 3, 4, 5, 6, 7, 8]);
            // The same bytes `crankPda` gives in TypeScript (ts/test/nonce.test.ts).
            let address = crank_address(&Address::new_from_array([7; 32]), &seed);
            assert_eq!(
                address.to_bytes(),
                [
                    38, 210, 140, 247, 138, 236, 229, 85, 217, 237, 171, 71, 102, 244, 187, 83,
                    233, 181, 59, 102, 20, 157, 91, 75, 238, 210, 163, 45, 153, 246, 8, 213
                ]
            );
        }
    }
}

/// Ephemeral token accounts (eata): SPL tokens that enter the rollup,
/// through MagicBlock's ephemeral SPL token program (`SPLxh1…`).
///
/// An owner has, per mint, an eata: the token program's PDA of `[owner,
/// mint]`, holding a balance backed by the program's vault for the mint on
/// mainnet ([`GlobalVault`](spl::GlobalVault)), whose token account is the vault PDA's
/// associated one. What the program in `@magicblock-labs/ephemeral-validator`
/// 2.0.3 did on a local private rollup (Broker's runs and
/// `scripts/spike-espl.mjs`, 10 and 11 Dec 2026):
///
/// * Once the eata is delegated, the rollup shows its balance as an
///   ordinary SPL token account at the owner's associated token address,
///   and tokens move there with ordinary SPL Token transfers. Only if that
///   associated account exists on mainnet when the rollup first loads it:
///   open it before delegating.
/// * Only the eata's owner may sign [`UndelegateEphemeralAta`](spl::UndelegateEphemeralAta) (its `payer`
///   is the owner): the program derives the eata from the signer and
///   refused anyone else (`require_eq_keys!(&derived_pda, ...)`,
///   `InvalidSeeds`). Undelegating writes the rollup balance back into the
///   eata on mainnet, from where the owner withdraws it.
/// * An owner the rollup holds as delegated (a program's delegated PDA)
///   cannot undelegate its eata: the Magic program then wants a fee vault
///   the token program does not pass ("An account required by the
///   instruction is missing"). A program that holds tokens in the rollup
///   gives them to a PDA it never creates or delegates (a custodian, as
///   `examples/sealed` does), which signs with its seeds.
///
/// * Anyone may send `DelegateEphemeralAta` for any owner's eata, to any
///   validator, and `CreateEphemeralAtaPermission` (flag 0) and
///   `DelegateEphemeralAtaPermission` for it, delegated or not
///   (`examples/sealed/tests/espl_deployed.rs`): a stranger can delegate an
///   eata holding a balance to a validator nobody runs, after which the
///   owner can never withdraw it, or freeze it behind a permission. So never
///   leave a balance in an undelegated eata longer than you must: deposit
///   and delegate in one transaction (a delegated eata cannot be delegated
///   again), and withdraw as soon as the undelegation lands.
///
/// Every official builder is re-exported as it is except three that the
/// deployed program refuses, which the kit builds itself:
/// [`CloseEphemeralAta`](spl::CloseEphemeralAta) (the owner signs),
/// [`DelegateEphemeralAta`](spl::DelegateEphemeralAta) (the payer must be writable) and
/// [`WithdrawSplTokens`](spl::WithdrawSplTokens) (the owner first, signing). The official
/// [`EphemeralAta`](spl::EphemeralAta) and [`GlobalVault`](spl::GlobalVault) sizes (72 and 32 bytes) are not the
/// deployed accounts' (80 and 65).
pub mod spl {
    use pinocchio::{
        cpi::{invoke_signed, Signer},
        error::ProgramError,
        instruction::{InstructionAccount, InstructionView},
        AccountView, Address, ProgramResult,
    };

    pub use super::sdk::spl::{
        CreateEphemeralAtaPermission, DelegateEphemeralAtaPermission, DepositSplTokens,
        EphemeralSplDiscriminator, InitializeEphemeralAta, InitializeGlobalVault,
        ResetEphemeralAtaPermission, UndelegateEphemeralAta, UndelegateEphemeralAtaPermission,
        ASSOCIATED_TOKEN_PROGRAM_ID, ESPL_TOKEN_PROGRAM_ID, TOKEN_PROGRAM_ID,
    };

    /// `DelegateEphemeralAta` with the payer writable: the program pays the
    /// delegation record's rent from it. The official builder (0.18.2,
    /// unchanged in 0.20.1) passes the payer read-only, and the delegation
    /// call inside fails with "writable privilege escalated" (Broker,
    /// b885e32). Same fields as the official one.
    pub struct DelegateEphemeralAta<'a> {
        pub payer: &'a AccountView,
        pub eata: &'a AccountView,
        pub espl_token_program: &'a AccountView,
        pub delegation_buffer: &'a AccountView,
        pub delegation_record: &'a AccountView,
        pub delegation_metadata: &'a AccountView,
        pub delegation_program: &'a AccountView,
        pub system_program: &'a AccountView,
        /// The rollup validator; `None` lets the delegation program choose.
        pub validator: Option<Address>,
    }

    impl DelegateEphemeralAta<'_> {
        pub fn invoke(&self) -> ProgramResult {
            self.invoke_signed(&[])
        }

        pub fn invoke_signed(&self, signers: &[Signer]) -> ProgramResult {
            let metas = [
                InstructionAccount::writable_signer(self.payer.address()),
                InstructionAccount::writable(self.eata.address()),
                InstructionAccount::readonly(self.espl_token_program.address()),
                InstructionAccount::writable(self.delegation_buffer.address()),
                InstructionAccount::writable(self.delegation_record.address()),
                InstructionAccount::writable(self.delegation_metadata.address()),
                InstructionAccount::readonly(self.delegation_program.address()),
                InstructionAccount::readonly(self.system_program.address()),
            ];
            let mut data = [0u8; 33];
            data[0] = EphemeralSplDiscriminator::DelegateEphemeralAta as u8;
            let len = match &self.validator {
                Some(validator) => {
                    data[1..].copy_from_slice(validator.as_ref());
                    33
                }
                None => 1,
            };
            invoke_signed(
                &InstructionView {
                    program_id: &ESPL_TOKEN_PROGRAM_ID,
                    accounts: &metas,
                    data: &data[..len],
                },
                &[
                    self.payer,
                    self.eata,
                    self.espl_token_program,
                    self.delegation_buffer,
                    self.delegation_record,
                    self.delegation_metadata,
                    self.delegation_program,
                    self.system_program,
                ],
                signers,
            )
        }
    }

    /// `WithdrawSplTokens` in the deployed program's order: the eata's
    /// owner first, signing. Pays `amount` of the eata's balance from the
    /// vault's token account into `destination`. The official builder puts
    /// its signer sixth and the program refused it: "require!(owner.
    /// is_signer()) failed, token_vault.rs:98" (Broker, e96a163; MagicBlock's
    /// own TypeScript SDK 0.20.1 also puts the owner first).
    pub struct WithdrawSplTokens<'a> {
        pub owner: &'a AccountView,
        pub eata: &'a AccountView,
        pub vault: &'a AccountView,
        pub mint: &'a AccountView,
        /// The vault's token account: the vault PDA's associated one.
        pub vault_ata: &'a AccountView,
        pub destination: &'a AccountView,
        pub token_program: &'a AccountView,
        pub amount: u64,
    }

    impl WithdrawSplTokens<'_> {
        pub fn invoke(&self) -> ProgramResult {
            self.invoke_signed(&[])
        }

        pub fn invoke_signed(&self, signers: &[Signer]) -> ProgramResult {
            let metas = [
                InstructionAccount::readonly_signer(self.owner.address()),
                InstructionAccount::writable(self.eata.address()),
                InstructionAccount::readonly(self.vault.address()),
                InstructionAccount::readonly(self.mint.address()),
                InstructionAccount::writable(self.vault_ata.address()),
                InstructionAccount::writable(self.destination.address()),
                InstructionAccount::readonly(self.token_program.address()),
            ];
            let mut data = [0u8; 9];
            data[0] = EphemeralSplDiscriminator::WithdrawSplTokens as u8;
            data[1..].copy_from_slice(&self.amount.to_le_bytes());
            invoke_signed(
                &InstructionView {
                    program_id: &ESPL_TOKEN_PROGRAM_ID,
                    accounts: &metas,
                    data: &data,
                },
                &[
                    self.owner,
                    self.eata,
                    self.vault,
                    self.mint,
                    self.vault_ata,
                    self.destination,
                    self.token_program,
                ],
                signers,
            )
        }
    }

    /// `CloseEphemeralAta` as the deployed program takes it: `[owner
    /// (signer), eata (w), recipient (w)]`, data the discriminator alone.
    /// Closes the owner's empty eata on Solana and pays its rent to
    /// `recipient`; an eata holding a balance is refused. The official
    /// builder (0.18.2) names the owner read-only and makes a payer sign
    /// instead, which the program refuses (`examples/sealed/tests/espl_deployed.rs`).
    pub struct CloseEphemeralAta<'a> {
        pub owner: &'a AccountView,
        pub eata: &'a AccountView,
        pub recipient: &'a AccountView,
    }

    impl CloseEphemeralAta<'_> {
        pub fn invoke(&self) -> ProgramResult {
            self.invoke_signed(&[])
        }

        pub fn invoke_signed(&self, signers: &[Signer]) -> ProgramResult {
            let metas = [
                InstructionAccount::readonly_signer(self.owner.address()),
                InstructionAccount::writable(self.eata.address()),
                InstructionAccount::writable(self.recipient.address()),
            ];
            invoke_signed(
                &InstructionView {
                    program_id: &ESPL_TOKEN_PROGRAM_ID,
                    accounts: &metas,
                    data: &[EphemeralSplDiscriminator::CloseEphemeralAta as u8],
                },
                &[self.owner, self.eata, self.recipient],
                signers,
            )
        }
    }

    /// An eata as the deployed program lays it out: 80 bytes, `owner [32],
    /// mint [32], amount u64`, its bump at byte 72, then padding. (The
    /// official crate says 72.)
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct EphemeralAta {
        pub owner: Address,
        pub mint: Address,
        pub amount: u64,
    }

    impl EphemeralAta {
        pub const LEN: usize = 80;
        pub const AMOUNT_OFFSET: usize = 64;
        pub const BUMP_OFFSET: usize = 72;

        pub fn find_pda(owner: &Address, mint: &Address) -> (Address, u8) {
            Address::find_program_address(&[owner.as_ref(), mint.as_ref()], &ESPL_TOKEN_PROGRAM_ID)
        }

        /// Refuses anything but the deployed account's 80 bytes.
        pub fn try_from_bytes(bytes: &[u8]) -> Result<Self, ProgramError> {
            if bytes.len() != Self::LEN {
                return Err(ProgramError::InvalidAccountData);
            }
            let key = |at: usize| Address::new_from_array(bytes[at..at + 32].try_into().unwrap());
            let mut amount = [0u8; 8];
            amount.copy_from_slice(&bytes[Self::AMOUNT_OFFSET..Self::AMOUNT_OFFSET + 8]);
            Ok(Self {
                owner: key(0),
                mint: key(32),
                amount: u64::from_le_bytes(amount),
            })
        }
    }

    /// The program's vault for a mint as deployed: 65 bytes, `mint [32],
    /// token_account [32], bump`. (The official crate says 32.)
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct GlobalVault {
        pub mint: Address,
        /// The vault PDA's associated token account, which holds the tokens.
        pub token_account: Address,
    }

    impl GlobalVault {
        pub const LEN: usize = 65;

        pub fn find_pda(mint: &Address) -> (Address, u8) {
            Address::find_program_address(&[mint.as_ref()], &ESPL_TOKEN_PROGRAM_ID)
        }

        /// Refuses anything but the deployed account's 65 bytes.
        pub fn try_from_bytes(bytes: &[u8]) -> Result<Self, ProgramError> {
            if bytes.len() != Self::LEN {
                return Err(ProgramError::InvalidAccountData);
            }
            let key = |at: usize| Address::new_from_array(bytes[at..at + 32].try_into().unwrap());
            Ok(Self {
                mint: key(0),
                token_account: key(32),
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_deployed_sizes_and_offsets() {
            let mut eata = [0u8; 80];
            eata[..32].copy_from_slice(&[1; 32]);
            eata[32..64].copy_from_slice(&[2; 32]);
            eata[64..72].copy_from_slice(&700u64.to_le_bytes());
            eata[72] = 254;
            let read = EphemeralAta::try_from_bytes(&eata).unwrap();
            assert_eq!(
                (read.owner, read.mint, read.amount),
                (
                    Address::new_from_array([1; 32]),
                    Address::new_from_array([2; 32]),
                    700
                )
            );
            assert!(
                EphemeralAta::try_from_bytes(&eata[..72]).is_err(),
                "the official 72"
            );
            let mut vault = [0u8; 65];
            vault[32..64].copy_from_slice(&[3; 32]);
            assert_eq!(
                GlobalVault::try_from_bytes(&vault).unwrap().token_account,
                Address::new_from_array([3; 32])
            );
            assert!(
                GlobalVault::try_from_bytes(&vault[..32]).is_err(),
                "the official 32"
            );
        }
    }
}
