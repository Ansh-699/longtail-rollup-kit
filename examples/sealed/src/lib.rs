//! Sealed: the spike program for the private rollup, written against
//! rollup-kit's `per` feature. The hosted devnet checks cover the sealed
//! book, a finite Hydra crank and the ephemeral SPL round trip. See
//! docs/devnet/README.md for the limits of the tests.
//!
//! One `Book` account (`"book"`) holds the best bid of a sealed auction.
//!
//! * `Seal` makes the book private with an empty member list, so no wallet
//!   can read it through the private rollup.
//! * `PlaceBid` lets any wallet, a member of nothing, make the program read
//!   and write the sealed book.
//! * `Schedule` has a Hydra crank call `Tick` on a timer; `Tick` refuses any
//!   other caller. `Cancel` ends the crank and takes its rent back.
//! * `Draw` asks the VRF program for randomness; `OnDraw` takes the callback
//!   and refuses any other caller.
//! * `OpenTokenAccount`, `DelegateTokenAccount`, `ReleaseTokenAccount`,
//!   `WithdrawTokens` and `CloseTokenAccount` take a token balance owned by
//!   the program into the rollup and back, through each of the kit's
//!   ephemeral token calls. The
//!   owner is the custodian, a PDA (`"custody"`) that is never created or
//!   delegated: an owner the rollup holds as delegated, such as the book,
//!   cannot undelegate its token account.
//!
//! What the devnet spike has to show is listed in the README.
#![no_std]

pinocchio::nostd_panic_handler!();

use pinocchio::{
    cpi::Signer, error::ProgramError, instruction::InstructionAccount, AccountView, Address,
    ProgramResult,
};
use pinocchio_system::instructions::Transfer;
use rollup_kit::{
    account::{bytes_mut, create_pda, init_header, load, load_mut, Layout},
    magicblock::{self, DelegationTail},
    per::{acl, crank, spl, vrf},
    seeds, Error as KitError, Reader,
};

include!(concat!(env!("OUT_DIR"), "/program_id.rs"));

pub mod opcode {
    pub const INIT: u8 = 0;
    pub const SEAL: u8 = 1;
    pub const PLACE_BID: u8 = 2;
    pub const SCHEDULE: u8 = 3;
    pub const TICK: u8 = 4;
    pub const DRAW: u8 = 5;
    pub const ON_DRAW: u8 = 6;
    pub const OPEN_TOKEN_ACCOUNT: u8 = 7;
    pub const DELEGATE_TOKEN_ACCOUNT: u8 = 8;
    pub const RELEASE_TOKEN_ACCOUNT: u8 = 9;
    pub const WITHDRAW_TOKENS: u8 = 10;
    pub const CANCEL: u8 = 11;
    pub const CLOSE_TOKEN_ACCOUNT: u8 = 12;
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidInstruction = 0x7000,
    Unauthorized = 0x7001,
}

impl From<Error> for ProgramError {
    fn from(error: Error) -> Self {
        ProgramError::Custom(error as u32)
    }
}

pub const BOOK_SEED: &[u8] = b"book";
/// The custodian: owns the program's ephemeral token accounts, never exists
/// as an account and is never delegated.
pub const CUSTODY_SEED: &[u8] = b"custody";
/// What the book takes into the rollup to sponsor its permission (sized as
/// the official crate sizes one with no members) and its crank.
pub const SPONSOR_LAMPORTS: u64 = magicblock::ephemeral_rent(acl::EphemeralPermission::size_of(0))
    + magicblock::ephemeral_rent(512);
/// Seed of the one crank this program schedules, before `Schedule` puts its
/// nonce in the last 8 bytes (`crank::nonce_seed`).
pub const CRANK_SEED: [u8; 32] = *b"sealed-tick-00000000000000000000";

/// This program's `["identity"]` PDA, which signs randomness requests.
/// Derived at compile time: doing it in the program costs hundreds of
/// thousands of compute units.
pub const PROGRAM_IDENTITY: ([u8; 32], u8) = vrf::program_identity_pda_const(&ID);
/// The VRF program's signer for callbacks into this program:
/// `["identity", this program]` under the VRF program.
pub const VRF_CALLBACK_SIGNER: Address =
    Address::new_from_array(vrf::scoped_vrf_identity_const(&ID).0);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Book {
    pub disc: [u8; 8],
    pub version: u8,
    pub bump: u8,
    pub _pad: [u8; 6],
    pub bids: u64,
    pub best: u64,
    pub best_bidder: [u8; 32],
    /// Times the crank ran `Tick`.
    pub ticks: u64,
    /// The crank `Schedule` created; `Tick` accepts no other caller.
    pub crank: [u8; 32],
    /// The last VRF output.
    pub randomness: [u8; 32],
}

unsafe impl Layout for Book {
    const DISC: [u8; 8] = *b"SEALBOOK";
}

const _: () = assert!(size_of::<Book>() == 136);

pub fn process_instruction(
    program_id: &Address,
    accounts: &mut [AccountView],
    data: &[u8],
) -> ProgramResult {
    if program_id != &ID {
        return Err(ProgramError::IncorrectProgramId);
    }
    let accounts: &[AccountView] = accounts;
    if data.starts_with(&magicblock::EXTERNAL_UNDELEGATE_DISCRIMINATOR) {
        return magicblock::external_undelegate(program_id, accounts, data);
    }
    let (&tag, rest) = data.split_first().ok_or(Error::InvalidInstruction)?;
    let data = &mut Reader(rest);
    use opcode::*;
    match tag {
        INIT => init(program_id, accounts, data),
        SEAL => seal(program_id, accounts),
        PLACE_BID => place_bid(program_id, accounts, data),
        SCHEDULE => schedule(program_id, accounts, data),
        TICK => tick(program_id, accounts),
        DRAW => draw(program_id, accounts, data),
        ON_DRAW => on_draw(program_id, accounts, data),
        OPEN_TOKEN_ACCOUNT => open_token_account(program_id, accounts),
        DELEGATE_TOKEN_ACCOUNT => delegate_token_account(accounts, data),
        RELEASE_TOKEN_ACCOUNT => release_token_account(program_id, accounts),
        WITHDRAW_TOKENS => withdraw_tokens(program_id, accounts, data),
        CANCEL => cancel(program_id, accounts),
        CLOSE_TOKEN_ACCOUNT => close_token_account(program_id, accounts),
        _ => Err(Error::InvalidInstruction.into()),
    }
}

fn load_book<'a>(
    view: &'a AccountView,
    program_id: &Address,
) -> Result<&'a mut Book, ProgramError> {
    load_mut::<Book, 1>(view, &[BOOK_SEED], program_id)
}

/// 0 `Init` (mainnet): `[payer (s,w), book (w), system_program]`, then a
/// delegation tail for the book when a validator is given. Data `validator
/// [32]` (zero = stay on mainnet).
fn init(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [payer, book, system, tail @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let validator = data.key()?;
    if !payer.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let (address, bump) = Address::find_program_address(&[BOOK_SEED], program_id);
    if *book.address() != address {
        return Err(KitError::InvalidAccount.into());
    }
    let b = [bump];
    let book_seeds = seeds!(BOOK_SEED, &b);
    let signer = Signer::from(&book_seeds);
    create_pda(
        payer,
        book,
        Book::LEN,
        program_id,
        core::slice::from_ref(&signer),
    )?;
    init_header::<Book>(bytes_mut(book), bump)?;
    if validator != [0; 32] {
        Transfer {
            from: payer,
            to: book,
            lamports: SPONSOR_LAMPORTS,
        }
        .invoke()?;
        magicblock::delegate(
            program_id,
            book,
            &[BOOK_SEED],
            &signer,
            payer,
            system,
            &DelegationTail::parse(tail)?,
            &Address::new_from_array(validator),
        )?;
    }
    Ok(())
}

/// 1 `Seal` (rollup; anyone): `[book (w), permission (w), magic_vault (w),
/// magic_program, permission_program]`. The book signs for itself and pays
/// the permission's rent.
fn seal(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [book, permission, magic_vault, magic_program, permission_program, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let state = load_book(book, program_id)?;
    if *permission.address() != acl::permission_pda_from_permissioned_account(book.address()) {
        return Err(KitError::InvalidAccount.into());
    }
    let b = [state.bump];
    let book_seeds = seeds!(BOOK_SEED, &b);
    acl::seal(
        book,
        permission,
        book,
        magic_vault,
        magic_program,
        permission_program,
        &[Signer::from(&book_seeds)],
    )
}

/// 2 `PlaceBid` (rollup; any wallet): `[bidder (s), book (w)]`, data `amount
/// u64`. The bidder is a member of nothing and cannot read the book; the
/// program reads and writes it for them. Earliest wins ties.
fn place_bid(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [bidder, book, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let amount = data.u64()?;
    if !bidder.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let state = load_book(book, program_id)?;
    state.bids = state
        .bids
        .checked_add(1)
        .ok_or(KitError::ArithmeticOverflow)?;
    if amount > state.best {
        state.best = amount;
        state.best_bidder = bidder.address().to_bytes();
    }
    Ok(())
}

/// 3 `Schedule` (rollup; once): `[book (w), crank (w), magic_vault (w),
/// magic_program, hydra_program, instructions_sysvar]`, data `nonce [8]`
/// (random, not all zeros), `interval_slots u64`, then optionally `runs
/// u64`, then optionally `start_slot u64`. Creates the crank, sponsored by
/// the book, that calls `Tick` every `interval_slots` rollup slots: forever,
/// or `runs` times when a count is given, the first run one interval from
/// now or at `start_slot` (then `runs` 0 is forever). The book is the
/// crank's authority, so `Cancel` can end it.
///
/// The crank's seed ends with the nonce, so its address cannot be known
/// before this runs, and the book keeps the address. One someone funded
/// first is refused (`AddressTaken`): send again with a fresh nonce.
fn schedule(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [book, crank_view, magic_vault, magic_program, hydra_program, instructions, ..] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let seed = crank::nonce_seed(CRANK_SEED, &magicblock::read_nonce(data)?);
    let interval_slots = data.u64()?;
    let mut optional = || -> Result<Option<u64>, ProgramError> {
        if data.0.is_empty() {
            Ok(None)
        } else {
            data.u64().map(Some)
        }
    };
    let runs = optional()?;
    let start_slot = optional()?;
    data.end()?;
    let state = load_book(book, program_id)?;
    if interval_slots == 0 || state.crank != [0; 32] {
        return Err(Error::InvalidInstruction.into());
    }
    state.crank = crank_view.address().to_bytes();
    let b = [state.bump];
    let book_seeds = seeds!(BOOK_SEED, &b);
    // Exactly what Hydra will send: `Tick` over the book and the
    // instructions sysvar. No signer, and neither the crank nor the cranker.
    let metas = [
        crank::SchedMeta::writable(book.address().to_bytes()),
        crank::SchedMeta::readonly(instructions.address().to_bytes()),
    ];
    let tick = crank::ScheduledIx {
        program_id: program_id.to_bytes(),
        metas: &metas,
        data: &[opcode::TICK],
    };
    let signers = [Signer::from(&book_seeds)];
    let authority = book.address().to_bytes();
    match (runs, start_slot) {
        (None, _) => crank::schedule(
            book,
            crank_view,
            magic_vault,
            magic_program,
            hydra_program,
            seed,
            authority,
            interval_slots,
            tick,
            &signers,
        ),
        (Some(runs), None) => crank::schedule_runs(
            book,
            crank_view,
            magic_vault,
            magic_program,
            hydra_program,
            seed,
            authority,
            interval_slots,
            runs,
            tick,
            &signers,
        ),
        (Some(runs), Some(start_slot)) => crank::schedule_at(
            book,
            crank_view,
            magic_vault,
            magic_program,
            hydra_program,
            seed,
            authority,
            start_slot,
            interval_slots,
            runs,
            tick,
            &signers,
        ),
    }
}

/// 11 `Cancel` (rollup; anyone): `[book (w), crank (w), magic_vault (w),
/// magic_program, hydra_program]`. Ends the book's crank, refunding its rent
/// to the book, and lets `Schedule` make a new one. A crank Hydra has
/// already closed (its runs done) is only forgotten.
fn cancel(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [book, crank_view, magic_vault, magic_program, hydra_program, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let state = load_book(book, program_id)?;
    if state.crank == [0; 32] || crank_view.address().to_bytes() != state.crank {
        return Err(KitError::InvalidAccount.into());
    }
    state.crank = [0; 32];
    if !crank_view.owned_by(&crank::HYDRA_EPHEMERAL_PROGRAM_ID) {
        return Ok(());
    }
    let b = [state.bump];
    let book_seeds = seeds!(BOOK_SEED, &b);
    crank::cancel(
        book,
        crank_view,
        magic_vault,
        magic_program,
        hydra_program,
        &[Signer::from(&book_seeds)],
    )
}

/// 4 `Tick` (rollup; the crank only): `[book (w), instructions_sysvar]`.
/// The instructions sysvar shows the Hydra `Trigger` that precedes this
/// instruction and the crank it ran for.
fn tick(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [book, instructions, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let state = load_book(book, program_id)?;
    crank::require_hydra_crank(instructions, &Address::new_from_array(state.crank), 0)
        .map_err(|_| Error::Unauthorized)?;
    state.ticks += 1;
    Ok(())
}

/// 5 `Draw` (anyone pays): `[payer (s,w), book, identity, oracle_queue (w),
/// system_program, slot_hashes, vrf_program]`, data `caller_seed [32]`.
/// Requests randomness; the VRF program answers with `OnDraw`.
fn draw(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [payer, book, identity, oracle_queue, system_program, slot_hashes, vrf_program, ..] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let caller_seed = data.key()?;
    load::<Book, 1>(book, &[BOOK_SEED], program_id, false)?;
    if identity.address().to_bytes() != PROGRAM_IDENTITY.0
        || *vrf_program.address() != vrf::VRF_PROGRAM_ID
    {
        return Err(KitError::InvalidAccount.into());
    }
    let callback_accounts = [InstructionAccount::writable(book.address())];
    let request = vrf::RequestRandomnessCpi {
        payer,
        program_identity: identity,
        oracle_queue,
        system_program,
        slot_hashes,
        vrf_program,
        request: vrf::RequestRandomness {
            high_priority: false,
            caller_seed,
            callback_program_id: program_id,
            callback_discriminator: &[opcode::ON_DRAW],
            callback_accounts_metas: &callback_accounts,
            callback_args: &[],
        },
    };
    let bump = [PROGRAM_IDENTITY.1];
    let identity_seeds = seeds!(vrf::IDENTITY_SEED, &bump);
    let mut buffer = [0u8; vrf::RequestRandomness::serialized_size_for(1, 1, 0)];
    request.invoke_signed(&mut buffer, &[Signer::from(&identity_seeds)])
}

/// 6 `OnDraw` (the VRF program's callback): `[vrf_signer (s), book (w)]`,
/// data `randomness [32]`. Only the VRF program can sign as its identity
/// PDA for this program.
fn on_draw(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [vrf_signer, book, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let randomness = data.key()?;
    if !vrf_signer.is_signer() || *vrf_signer.address() != VRF_CALLBACK_SIGNER {
        return Err(Error::Unauthorized.into());
    }
    load_book(book, program_id)?.randomness = randomness;
    Ok(())
}

/// The custodian's bump, after checking `custodian` is its address.
fn custodian_bump(program_id: &Address, custodian: &AccountView) -> Result<u8, ProgramError> {
    let (address, bump) = Address::find_program_address(&[CUSTODY_SEED], program_id);
    if *custodian.address() != address {
        return Err(KitError::InvalidAccount.into());
    }
    Ok(bump)
}

fn check_espl(espl_program: &AccountView) -> ProgramResult {
    if *espl_program.address() != spl::ESPL_TOKEN_PROGRAM_ID {
        return Err(KitError::InvalidAccount.into());
    }
    Ok(())
}

/// 7 `OpenTokenAccount` (mainnet; anyone pays): `[payer (s,w), custodian,
/// eata (w), mint, system_program, espl_program]`. Opens the custodian's
/// ephemeral token account for `mint`. Tokens reach it with the token
/// program's own deposit, which anyone holding them can send.
fn open_token_account(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [payer, custodian, eata, mint, system_program, espl_program, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    custodian_bump(program_id, custodian)?;
    check_espl(espl_program)?;
    spl::InitializeEphemeralAta {
        payer,
        eata,
        user: custodian,
        mint,
        system_program,
    }
    .invoke()
}

/// 8 `DelegateTokenAccount` (mainnet; anyone pays): `[payer (s,w), eata
/// (w), espl_program, buffer (w), record (w), metadata (w),
/// delegation_program, system_program]`, data `validator [32]`. Hands an
/// eata to the rollup. The custodian's associated token account must exist
/// on mainnet first: the rollup shows the balance there.
fn delegate_token_account(accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [payer, eata, espl_program, buffer, record, metadata, delegation_program, system_program, ..] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let validator = data.key()?;
    check_espl(espl_program)?;
    spl::DelegateEphemeralAta {
        payer,
        eata,
        espl_token_program: espl_program,
        delegation_buffer: buffer,
        delegation_record: record,
        delegation_metadata: metadata,
        delegation_program,
        system_program,
        validator: Some(Address::new_from_array(validator)),
    }
    .invoke()
}

/// 9 `ReleaseTokenAccount` (rollup; anyone): `[custodian, token_account (w),
/// eata, magic_context (w), magic_program, espl_program]`. Sends the
/// custodian's balance back: the rollup balance at its associated token
/// account is written into its eata on mainnet. Only the owner may, so the
/// custodian signs with its seeds.
fn release_token_account(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [custodian, token_account, eata, magic_context, magic_program, espl_program, ..] = accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let bump = [custodian_bump(program_id, custodian)?];
    check_espl(espl_program)?;
    let custody = seeds!(CUSTODY_SEED, &bump);
    spl::UndelegateEphemeralAta {
        payer: custodian,
        user_ata: token_account,
        eata,
        magic_context,
        magic_program,
    }
    .invoke_signed(&[Signer::from(&custody)])
}

/// 10 `WithdrawTokens` (mainnet; anyone): `[custodian, eata (w), vault, mint,
/// vault_ata (w), destination (w), token_program, espl_program]`, data
/// `amount u64`. Pays `amount` of the custodian's eata from the vault into
/// `destination`, the custodian signing as the owner.
fn withdraw_tokens(
    program_id: &Address,
    accounts: &[AccountView],
    data: &mut Reader,
) -> ProgramResult {
    let [custodian, eata, vault, mint, vault_ata, destination, token_program, espl_program, ..] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let amount = data.u64()?;
    let bump = [custodian_bump(program_id, custodian)?];
    check_espl(espl_program)?;
    let custody = seeds!(CUSTODY_SEED, &bump);
    spl::WithdrawSplTokens {
        owner: custodian,
        eata,
        vault,
        mint,
        vault_ata,
        destination,
        token_program,
        amount,
    }
    .invoke_signed(&[Signer::from(&custody)])
}

/// 12 `CloseTokenAccount` (mainnet; anyone): `[custodian, eata (w),
/// recipient (w), espl_program]`. Closes the custodian's empty ephemeral
/// token account, the custodian signing, its rent to `recipient`.
fn close_token_account(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [custodian, eata, recipient, espl_program, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let bump = [custodian_bump(program_id, custodian)?];
    check_espl(espl_program)?;
    let custody = seeds!(CUSTODY_SEED, &bump);
    spl::CloseEphemeralAta {
        owner: custodian,
        eata,
        recipient,
    }
    .invoke_signed(&[Signer::from(&custody)])
}

#[cfg(feature = "bpf-entrypoint")]
mod entrypoint {
    use pinocchio::{no_allocator, program_entrypoint, AccountView, Address, ProgramResult};

    program_entrypoint!(process_instruction);
    // The official crate links `alloc`; nothing this program calls uses it.
    no_allocator!();

    fn process_instruction(
        program_id: &Address,
        accounts: &mut [AccountView],
        data: &[u8],
    ) -> ProgramResult {
        crate::process_instruction(program_id, accounts, data)
    }
}
