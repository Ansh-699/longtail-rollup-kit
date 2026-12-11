//! Counter: the smallest program that uses every part of rollup-kit. Copy
//! its shape for a product program.
//!
//! One counter per wallet lives in the rollup. A reporter posts a reference
//! value into a rollup-only board; bumping a counter needs a fresh value.
//! Settling commits the counter to mainnet with an action that records the
//! count in a mainnet-only tally.
//!
//! | Account | Seeds | Where | Holds |
//! | --- | --- | --- | --- |
//! | `Config` | `"config"` | mainnet only, read in the rollup | admin, reporter, validator |
//! | `Sponsor` | `"sponsor"` | delegated | pays commit fees, sponsors the board, keeps its nonce |
//! | `Counter` | `"counter", owner` | delegated | count, settled count |
//! | `Board` | `"board", nonce` | rollup only (ephemeral) | the reference `Slot` |
//! | `Tally` | `"tally", owner` | mainnet only | the recorded outcome |
//! | `Session` | `"session", owner, key` | mainnet only, read in the rollup | a key that may bump |
//!
//! **Modes.** `Config.validator` picks the mode at `Init`. All zeros is
//! local mode: nothing is delegated, the board is an ordinary program
//! account and nothing is committed, so LiteSVM runs every instruction.
//! Anything else is rollup mode. Every check runs in both.
//!
//! **The board's address.** At a fixed address anyone could block the
//! board for good by sending lamports there on Solana before `InitBoard`
//! (the rollup then refuses to create it). So `InitBoard` takes a nonce the
//! caller picks at random, makes the board at `["board", nonce]` and writes
//! the nonce into the sponsor in the same transaction; every reader derives
//! the board from the sponsor's nonce. An address someone did fund is
//! refused with `AddressTaken`, and the caller tries a fresh nonce.
#![no_std]

pinocchio::nostd_panic_handler!();

use pinocchio::{cpi::Signer, error::ProgramError, AccountView, Address, ProgramResult};
use pinocchio_system::instructions::Transfer;
use rollup_kit::{
    account::{
        bytes, bytes_mut, cast, close_account, create_pda, init_header, load, load_mut, now,
        require_upgrade_authority, Layout,
    },
    magicblock::{self, Commit, DelegationTail},
    reference::{Caps, Slot},
    seeds, session, Error as KitError, Reader,
};

include!(concat!(env!("OUT_DIR"), "/program_id.rs"));

/// First data byte. Keep opcodes below 196: the undelegate callback's
/// discriminator starts with that byte and is routed before dispatch.
pub mod opcode {
    pub const INIT: u8 = 0;
    pub const OPEN: u8 = 1;
    pub const INIT_BOARD: u8 = 2;
    pub const POST_REFERENCE: u8 = 3;
    pub const BUMP: u8 = 4;
    pub const SETTLE: u8 = 5;
    pub const RECORD: u8 = 6;
    pub const CHECKPOINT: u8 = 7;
    pub const RELEASE: u8 = 8;
    pub const CLOSE: u8 = 9;
    pub const OPEN_SESSION: u8 = 10;
    pub const CLOSE_SESSION: u8 = 11;
    pub const CLOSE_BOARD: u8 = 12;
    pub const EXIT: u8 = 13;
    pub const RESEND: u8 = 14;
}

/// The program's own errors. The kit's are `0x6B00..=0x6BFF`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidInstruction = 0x7000,
    Unauthorized = 0x7001,
    /// No reference value newer than `MAX_REFERENCE_AGE` seconds.
    StaleReference = 0x7002,
    /// The count is not settled, or the settled count is not recorded yet.
    NotSettled = 0x7003,
}

impl From<Error> for ProgramError {
    fn from(error: Error) -> Self {
        ProgramError::Custom(error as u32)
    }
}

pub const CONFIG_SEED: &[u8] = b"config";
pub const SPONSOR_SEED: &[u8] = b"sponsor";
pub const COUNTER_SEED: &[u8] = b"counter";
pub const BOARD_SEED: &[u8] = b"board";
pub const TALLY_SEED: &[u8] = b"tally";

/// The one thing a session may do.
pub const ACTION_BUMP: u8 = 1;
pub const MAX_SESSION_SECONDS: i64 = 7 * 24 * 3600;
/// A bump needs a reference value at most this old, in seconds.
pub const MAX_REFERENCE_AGE: i64 = 10;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    pub disc: [u8; 8],
    pub version: u8,
    pub bump: u8,
    pub _pad: [u8; 6],
    pub admin: [u8; 32],
    pub reporter: [u8; 32],
    /// MagicBlock validator the sponsor and the counters are delegated to.
    /// All zero = local mode.
    pub validator: [u8; 32],
}

impl Config {
    pub fn rollup(&self) -> bool {
        self.validator != [0; 32]
    }
}

/// The program's fee payer in the rollup: signs commits, pays their fees
/// and the rent of the ephemeral board.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Sponsor {
    pub disc: [u8; 8],
    pub version: u8,
    pub bump: u8,
    pub _pad: [u8; 6],
    /// Commit intents scheduled.
    pub commits: u64,
    /// The board's last seed; zeros while there is no board.
    pub board_nonce: magicblock::Nonce,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Counter {
    pub disc: [u8; 8],
    pub version: u8,
    pub bump: u8,
    pub _pad: [u8; 6],
    pub owner: [u8; 32],
    pub count: u64,
    /// `count` as of the last `Settle`: what `Record` copies to mainnet.
    pub settled: u64,
    /// The reference value at the last bump.
    pub last_value: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Board {
    pub disc: [u8; 8],
    pub version: u8,
    pub bump: u8,
    pub _pad: [u8; 6],
    pub slot: Slot,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Tally {
    pub disc: [u8; 8],
    pub version: u8,
    pub bump: u8,
    pub _pad: [u8; 6],
    pub owner: [u8; 32],
    pub recorded: u64,
    /// Times `Record` changed `recorded`.
    pub records: u64,
}

unsafe impl Layout for Config {
    const DISC: [u8; 8] = *b"CTRCONFG";
}
unsafe impl Layout for Sponsor {
    const DISC: [u8; 8] = *b"CTRSPNSR";
}
unsafe impl Layout for Counter {
    const DISC: [u8; 8] = *b"CTRCOUNT";
}
unsafe impl Layout for Board {
    const DISC: [u8; 8] = *b"CTRBOARD";
}
unsafe impl Layout for Tally {
    const DISC: [u8; 8] = *b"CTRTALLY";
}

const _: () = {
    assert!(size_of::<Config>() == 112);
    assert!(size_of::<Sponsor>() == 32);
    assert!(size_of::<Counter>() == 72);
    assert!(size_of::<Board>() == 48);
    assert!(size_of::<Tally>() == 64);
};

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
        OPEN => open(program_id, accounts),
        INIT_BOARD => init_board(program_id, accounts, data),
        POST_REFERENCE => post_reference(program_id, accounts, data),
        BUMP => bump(program_id, accounts, data),
        SETTLE => settle(program_id, accounts),
        RECORD => record(program_id, accounts),
        CHECKPOINT => checkpoint(program_id, accounts),
        RELEASE => release(program_id, accounts),
        CLOSE => close(program_id, accounts),
        OPEN_SESSION => session::open(program_id, accounts, data, ACTION_BUMP, MAX_SESSION_SECONDS),
        CLOSE_SESSION => session::close(program_id, accounts),
        CLOSE_BOARD => close_board(program_id, accounts),
        EXIT => exit(program_id, accounts),
        RESEND => resend(program_id, accounts),
        _ => Err(Error::InvalidInstruction.into()),
    }
}

fn load_config<'a>(
    view: &'a AccountView,
    program_id: &Address,
) -> Result<&'a Config, ProgramError> {
    load::<Config, 1>(view, &[CONFIG_SEED], program_id, false)
}

fn load_sponsor<'a>(
    view: &'a AccountView,
    program_id: &Address,
) -> Result<&'a mut Sponsor, ProgramError> {
    load_mut::<Sponsor, 1>(view, &[SPONSOR_SEED], program_id)
}

/// The board's nonce, kept by the sponsor: every reader finds the board
/// through it.
fn board_nonce(
    sponsor: &AccountView,
    program_id: &Address,
) -> Result<magicblock::Nonce, ProgramError> {
    Ok(load::<Sponsor, 1>(sponsor, &[SPONSOR_SEED], program_id, false)?.board_nonce)
}

/// 0 `Init` (mainnet; once, by the program's upgrade authority): `[admin
/// (s,w), config (w), sponsor (w), system_program, program_data]`, then in
/// rollup mode one delegation tail for the sponsor. Data `validator [32]`
/// (zero = local mode), `reporter [32]`.
///
/// The admin must be the upgrade authority recorded in `program_data`, the
/// program's ProgramData account: otherwise anyone could init a fresh
/// deploy first and own its configuration.
fn init(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [admin, config, sponsor, system, program_data, tail @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let validator = data.key()?;
    let reporter = data.key()?;
    require_upgrade_authority(program_id, program_data, admin)?;
    let (config_address, config_bump) = Address::find_program_address(&[CONFIG_SEED], program_id);
    let (sponsor_address, sponsor_bump) =
        Address::find_program_address(&[SPONSOR_SEED], program_id);
    if *config.address() != config_address || *sponsor.address() != sponsor_address {
        return Err(KitError::InvalidAccount.into());
    }
    let cb = [config_bump];
    create_pda(
        admin,
        config,
        Config::LEN,
        program_id,
        &[Signer::from(&seeds!(CONFIG_SEED, &cb))],
    )?;
    let state = init_header::<Config>(bytes_mut(config), config_bump)?;
    state.admin = admin.address().to_bytes();
    state.reporter = reporter;
    state.validator = validator;

    let sb = [sponsor_bump];
    let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
    let sponsor_signer = Signer::from(&sponsor_seeds);
    create_pda(
        admin,
        sponsor,
        Sponsor::LEN,
        program_id,
        core::slice::from_ref(&sponsor_signer),
    )?;
    init_header::<Sponsor>(bytes_mut(sponsor), sponsor_bump)?;

    if state.rollup() {
        // Lamports the sponsor takes into the rollup to pay the board's rent.
        Transfer {
            from: admin,
            to: sponsor,
            lamports: magicblock::ephemeral_rent(Board::LEN),
        }
        .invoke()?;
        magicblock::delegate(
            program_id,
            sponsor,
            &[SPONSOR_SEED],
            &sponsor_signer,
            admin,
            system,
            &DelegationTail::parse(tail)?,
            &Address::new_from_array(validator),
        )?;
    }
    Ok(())
}

/// 1 `Open` (mainnet): `[owner (s,w), config, counter (w), tally (w),
/// system_program]`, then in rollup mode one delegation tail for the
/// counter. The tally stays on mainnet.
fn open(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [owner, config, counter, tally, system, tail @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !owner.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let state = load_config(config, program_id)?;
    let key = owner.address().to_bytes();
    let (counter_address, counter_bump) =
        Address::find_program_address(&[COUNTER_SEED, &key], program_id);
    let (tally_address, tally_bump) =
        Address::find_program_address(&[TALLY_SEED, &key], program_id);
    if *counter.address() != counter_address || *tally.address() != tally_address {
        return Err(KitError::InvalidAccount.into());
    }
    let cb = [counter_bump];
    let counter_seeds = seeds!(COUNTER_SEED, &key, &cb);
    let counter_signer = Signer::from(&counter_seeds);
    create_pda(
        owner,
        counter,
        Counter::LEN,
        program_id,
        core::slice::from_ref(&counter_signer),
    )?;
    init_header::<Counter>(bytes_mut(counter), counter_bump)?.owner = key;

    let tb = [tally_bump];
    create_pda(
        owner,
        tally,
        Tally::LEN,
        program_id,
        &[Signer::from(&seeds!(TALLY_SEED, &key, &tb))],
    )?;
    init_header::<Tally>(bytes_mut(tally), tally_bump)?.owner = key;

    if state.rollup() {
        magicblock::delegate(
            program_id,
            counter,
            &[COUNTER_SEED, &key],
            &counter_signer,
            owner,
            system,
            &DelegationTail::parse(tail)?,
            &Address::new_from_array(state.validator),
        )?;
    }
    Ok(())
}

/// 2 `InitBoard` (rollup; anyone, while there is no board): `[payer (s,w),
/// config, sponsor (w), board (w), system_program, magic_vault (w),
/// magic_program]`, data `nonce [8]` (random, not all zeros).
///
/// In rollup mode the board is a MagicBlock ephemeral account sponsored by
/// the sponsor: it exists only in the rollup and can never be committed. In
/// local mode it is an ordinary program account paid by `payer`. Either
/// way it is `["board", nonce]`, and the sponsor keeps the nonce. An
/// address that holds lamports is refused (`AddressTaken`): send again with
/// a fresh nonce.
fn init_board(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [payer, config, sponsor, board, _system, magic_vault, magic_program, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let nonce = magicblock::read_nonce(data)?;
    let state = load_config(config, program_id)?;
    let sponsor_state = load_sponsor(sponsor, program_id)?;
    if sponsor_state.board_nonce != [0; 8] {
        return Err(KitError::AlreadyInitialized.into());
    }
    let (address, bump) = Address::find_program_address(&[BOARD_SEED, &nonce], program_id);
    if *board.address() != address {
        return Err(KitError::InvalidAccount.into());
    }
    let b = [bump];
    let board_seeds = seeds!(BOARD_SEED, &nonce, &b);
    let board_signer = Signer::from(&board_seeds);
    if state.rollup() {
        let sb = [sponsor_state.bump];
        let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
        magicblock::create_ephemeral(
            sponsor,
            board,
            magic_vault,
            magic_program,
            Board::LEN as u32,
            &[Signer::from(&sponsor_seeds), board_signer],
        )?;
    } else {
        if !payer.is_signer() {
            return Err(ProgramError::MissingRequiredSignature);
        }
        create_pda(payer, board, Board::LEN, program_id, &[board_signer])?;
    }
    init_header::<Board>(bytes_mut(board), bump)?;
    sponsor_state.board_nonce = nonce;
    Ok(())
}

/// 3 `PostReference` (rollup; the reporter): `[reporter (s), config,
/// sponsor, board (w)]`, data `value i64, confidence u64, publish_time
/// i64`.
fn post_reference(
    program_id: &Address,
    accounts: &[AccountView],
    data: &mut Reader,
) -> ProgramResult {
    let [reporter, config, sponsor, board, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let value = data.i64()?;
    let confidence = data.u64()?;
    let publish_time = data.i64()?;
    let state = load_config(config, program_id)?;
    if !reporter.is_signer() || reporter.address().to_bytes() != state.reporter {
        return Err(Error::Unauthorized.into());
    }
    let nonce = board_nonce(sponsor, program_id)?;
    let board = load_mut::<Board, 2>(board, &[BOARD_SEED, &nonce], program_id)?;
    board
        .slot
        .post(value, confidence, publish_time, now()?, &Caps::DEFAULT)?;
    Ok(())
}

/// 4 `Bump` (rollup): `[signer (s), counter (w), sponsor, board]`, then
/// the `Session` of `(owner, signer)` when the signer is not the owner.
/// Data `amount u64`. The counter names its owner, so a session key can act
/// for it.
fn bump(program_id: &Address, accounts: &[AccountView], data: &mut Reader) -> ProgramResult {
    let [signer, counter, sponsor, board, rest @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let amount = data.u64()?;
    let owner = cast::<Counter>(bytes(counter))?.owner;
    session::authorize(program_id, signer, &owner, rest.first(), ACTION_BUMP)?;
    let state = load_mut::<Counter, 2>(counter, &[COUNTER_SEED, &owner], program_id)?;
    let nonce = board_nonce(sponsor, program_id)?;
    let board = load::<Board, 2>(board, &[BOARD_SEED, &nonce], program_id, false)?;
    if !board.slot.is_fresh(now()?, MAX_REFERENCE_AGE) {
        return Err(Error::StaleReference.into());
    }
    state.count = state
        .count
        .checked_add(amount)
        .ok_or(KitError::ArithmeticOverflow)?;
    state.last_value = board.slot.value;
    Ok(())
}

/// 5 `Settle` (rollup; the owner's own signature, never a session):
/// `[owner (s), config, counter (w), sponsor (w), tally]`, then in rollup
/// mode `[magic_context (w), fee_vault (w), magic_program]`.
///
/// Marks the count settled and commits the counter with a post-commit
/// action that calls `Record` on mainnet. `tally` is only named in that
/// action; `Record` checks it.
fn settle(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [owner, config, counter, sponsor, tally, rest @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !owner.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let config_state = load_config(config, program_id)?;
    // The counter of the signer: only the owner passes.
    let key = owner.address().to_bytes();
    let state = load_mut::<Counter, 2>(counter, &[COUNTER_SEED, &key], program_id)?;
    let sponsor_state = load_sponsor(sponsor, program_id)?;
    state.settled = state.count;

    if config_state.rollup() {
        sponsor_state.commits += 1;
        let commit = Commit::parse(rest, sponsor, &config_state.validator)?;
        let sb = [sponsor_state.bump];
        let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
        commit.commit_with_action(
            counter,
            &Signer::from(&sponsor_seeds),
            program_id,
            &[opcode::RECORD],
            &[(counter.address(), false), (tally.address(), true)],
        )?;
    }
    Ok(())
}

/// 6 `Record` (mainnet; anyone; also the post-commit action of `Settle`):
/// `[counter, tally (w)]`; trailing accounts the delegation program appends
/// to an action are ignored.
///
/// Reads only the counter's committed state and is idempotent, so anyone
/// can send it again when the action was dropped.
fn record(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [counter, tally, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let owner = cast::<Counter>(bytes(counter))?.owner;
    // `true`: while the counter is delegated its mainnet copy belongs to
    // the delegation program and holds the last commit.
    let state = load::<Counter, 2>(counter, &[COUNTER_SEED, &owner], program_id, true)?;
    let tally = load_mut::<Tally, 2>(tally, &[TALLY_SEED, &owner], program_id)?;
    if state.settled > tally.recorded {
        tally.recorded = state.settled;
        tally.records += 1;
    }
    Ok(())
}

/// 7 `Checkpoint` (rollup; the admin, since every commit costs the sponsor
/// a fee): `[admin (s), config, counter (w), sponsor (w)]`, then in rollup
/// mode the commit tail. Commits the counter and the sponsor itself, in one
/// intent.
fn checkpoint(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [admin, config, counter, sponsor, rest @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let config_state = load_config(config, program_id)?;
    if !admin.is_signer() || admin.address().to_bytes() != config_state.admin {
        return Err(Error::Unauthorized.into());
    }
    let owner = cast::<Counter>(bytes(counter))?.owner;
    load_mut::<Counter, 2>(counter, &[COUNTER_SEED, &owner], program_id)?;
    let sponsor_state = load_sponsor(sponsor, program_id)?;
    if config_state.rollup() {
        sponsor_state.commits += 1;
        let commit = Commit::parse(rest, sponsor, &config_state.validator)?;
        let sb = [sponsor_state.bump];
        let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
        commit.commit_two(counter, sponsor, &Signer::from(&sponsor_seeds))?;
    }
    Ok(())
}

/// 8 `Release` (rollup; the owner): `[owner (s), config, counter (w),
/// sponsor (w)]`, then in rollup mode the commit tail. For a counter whose
/// count is settled: commits it and hands it back to mainnet for `Close`.
/// Only a check in local mode.
fn release(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [owner, config, counter, sponsor, rest @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !owner.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let config_state = load_config(config, program_id)?;
    let key = owner.address().to_bytes();
    let state = load_mut::<Counter, 2>(counter, &[COUNTER_SEED, &key], program_id)?;
    let sponsor_state = load_sponsor(sponsor, program_id)?;
    if state.settled != state.count {
        return Err(Error::NotSettled.into());
    }
    if config_state.rollup() {
        sponsor_state.commits += 1;
        let commit = Commit::parse(rest, sponsor, &config_state.validator)?;
        let sb = [sponsor_state.bump];
        let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
        commit.commit_and_undelegate(counter, None, &Signer::from(&sponsor_seeds))?;
    }
    Ok(())
}

/// 9 `Close` (mainnet; the owner): `[owner (s,w), counter (w), tally (w)]`.
/// Needs the counter back on mainnet (in rollup mode: after `Release`) and
/// its settled count recorded. Both accounts close to the owner.
fn close(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [owner, counter, tally, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !owner.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let key = owner.address().to_bytes();
    // Owned by this program again, not the delegation program.
    let state = load_mut::<Counter, 2>(counter, &[COUNTER_SEED, &key], program_id)?;
    let recorded = load_mut::<Tally, 2>(tally, &[TALLY_SEED, &key], program_id)?.recorded;
    if state.settled != state.count || recorded != state.settled {
        return Err(Error::NotSettled.into());
    }
    close_account(counter, owner)?;
    close_account(tally, owner)
}

/// 12 `CloseBoard` (rollup; the admin): `[admin (s,w), config, sponsor (w),
/// board (w), magic_vault (w), magic_program]`. An ephemeral close refunds
/// the sponsor; a local-mode board closes to the admin. The sponsor forgets
/// the nonce, so `InitBoard` can make another board.
fn close_board(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [admin, config, sponsor, board, magic_vault, magic_program, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let state = load_config(config, program_id)?;
    if !admin.is_signer() || admin.address().to_bytes() != state.admin {
        return Err(Error::Unauthorized.into());
    }
    let sponsor_state = load_sponsor(sponsor, program_id)?;
    load_mut::<Board, 2>(board, &[BOARD_SEED, &sponsor_state.board_nonce], program_id)?;
    sponsor_state.board_nonce = [0; 8];
    if state.rollup() {
        let sb = [sponsor_state.bump];
        let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
        magicblock::close_ephemeral(
            sponsor,
            board,
            magic_vault,
            magic_program,
            &Signer::from(&sponsor_seeds),
        )
    } else {
        close_account(board, admin)
    }
}

/// 13 `Exit` (rollup; the owner's own signature): `[owner (s), config,
/// counter (w), sponsor (w), tally]`, then in rollup mode the commit tail.
/// `Settle` and `Release` in one: marks the count settled, commits the
/// counter and hands it back to mainnet, with `Record` as the action that
/// runs there once the counter is back. Only the mark in local mode.
fn exit(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [owner, config, counter, sponsor, tally, rest @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    if !owner.is_signer() {
        return Err(ProgramError::MissingRequiredSignature);
    }
    let config_state = load_config(config, program_id)?;
    let key = owner.address().to_bytes();
    let state = load_mut::<Counter, 2>(counter, &[COUNTER_SEED, &key], program_id)?;
    let sponsor_state = load_sponsor(sponsor, program_id)?;
    state.settled = state.count;

    if config_state.rollup() {
        sponsor_state.commits += 1;
        let commit = Commit::parse(rest, sponsor, &config_state.validator)?;
        let sb = [sponsor_state.bump];
        let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
        commit.commit_and_undelegate_with_action(
            counter,
            &Signer::from(&sponsor_seeds),
            program_id,
            &[opcode::RECORD],
            &[(counter.address(), false), (tally.address(), true)],
        )?;
    }
    Ok(())
}

/// 14 `Resend` (rollup; the admin, since it costs the sponsor a commit):
/// `[admin (s), config, sponsor (w), counter, tally]`, then in rollup mode
/// the commit tail. Schedules `Record` for a counter again, for when the
/// action of its `Settle` was dropped and nobody sent it on mainnet.
///
/// An intent needs a committed account, and here that is the sponsor
/// itself: the fee payer is also the account the commit names. Only the
/// checks in local mode.
fn resend(program_id: &Address, accounts: &[AccountView]) -> ProgramResult {
    let [admin, config, sponsor, counter, tally, rest @ ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    let config_state = load_config(config, program_id)?;
    if !admin.is_signer() || admin.address().to_bytes() != config_state.admin {
        return Err(Error::Unauthorized.into());
    }
    let sponsor_state = load_sponsor(sponsor, program_id)?;
    let owner = cast::<Counter>(bytes(counter))?.owner;
    load::<Counter, 2>(counter, &[COUNTER_SEED, &owner], program_id, true)?;

    if config_state.rollup() {
        sponsor_state.commits += 1;
        let commit = Commit::parse(rest, sponsor, &config_state.validator)?;
        let sb = [sponsor_state.bump];
        let sponsor_seeds = seeds!(SPONSOR_SEED, &sb);
        commit.commit_with_action(
            sponsor,
            &Signer::from(&sponsor_seeds),
            program_id,
            &[opcode::RECORD],
            &[(counter.address(), false), (tally.address(), true)],
        )?;
    }
    Ok(())
}

#[cfg(feature = "bpf-entrypoint")]
mod entrypoint {
    use pinocchio::{no_allocator, program_entrypoint, AccountView, Address, ProgramResult};

    program_entrypoint!(process_instruction);
    no_allocator!();

    fn process_instruction(
        program_id: &Address,
        accounts: &mut [AccountView],
        data: &[u8],
    ) -> ProgramResult {
        crate::process_instruction(program_id, accounts, data)
    }
}
