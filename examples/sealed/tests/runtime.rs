#![cfg(feature = "runtime-tests")]
//! The built `sealed.so` in LiteSVM, with a recorder in place of each
//! program it calls (permission, Hydra, VRF, ephemeral SPL). The recorder
//! accepts everything, so these tests show only what leaves this program:
//!
//! * the calls of the official crate run under `no_allocator!()` (an
//!   allocation would abort the transaction),
//! * each CPI carries the accounts, signers and bytes written below,
//! * the program's own checks refuse what they should.
//!
//! What the real programs do with these calls is not tested anywhere yet.

use rollup_kit::per::{acl, crank, spl, vrf};
use rollup_kit::pinocchio::error::ProgramError;
use rollup_kit::Error as KitError;
use rollup_kit_test::*;
use sealed::{opcode::*, Book, Error, BOOK_SEED, CRANK_SEED, CUSTODY_SEED, ID, PROGRAM_IDENTITY};

/// `Sysvar1nstructions1111111111111111111111111`.
const INSTRUCTIONS_SYSVAR: Address = Address::new_from_array([
    6, 167, 213, 23, 24, 123, 209, 102, 53, 218, 212, 4, 85, 253, 194, 192, 193, 36, 198, 143, 33,
    86, 117, 165, 219, 186, 203, 95, 8, 0, 0, 0,
]);
const HYDRA: Address = crank::HYDRA_EPHEMERAL_PROGRAM_ID;
/// The nonce `schedule` sends.
const NONCE: [u8; 8] = [3; 8];

fn book() -> Address {
    Address::find_program_address(&[BOOK_SEED], &ID).0
}

/// The crank seed `Schedule` makes from `nonce`.
fn seed(nonce: &[u8; 8]) -> [u8; 32] {
    crank::nonce_seed(CRANK_SEED, nonce)
}

/// Where `Schedule` with `nonce` puts the crank.
fn crank_at(nonce: &[u8; 8]) -> Address {
    crank::crank_address(&book(), &seed(nonce))
}

/// The program, a recorder at every program it calls, and an initialised
/// book (not delegated: LiteSVM is one ledger).
fn setup() -> Env {
    let mut env = Env::new(ID, program_so!("sealed"));
    for program in [
        acl::PERMISSION_PROGRAM_ID,
        HYDRA,
        vrf::VRF_PROGRAM_ID,
        spl::ESPL_TOKEN_PROGRAM_ID,
    ] {
        env.load_recorder(program);
    }
    let mut data = vec![INIT];
    data.extend_from_slice(&[0; 32]);
    let accounts = vec![ws(env.payer.pubkey()), w(book()), r(SYSTEM)];
    env.send_payer(env.ix(data, accounts)).expect("Init");
    env
}

fn seen(call: &MagicCall) -> Vec<(Address, bool, bool)> {
    call.accounts
        .iter()
        .map(|a| (a.address, a.is_signer, a.is_writable))
        .collect()
}

#[test]
fn init_creates_the_book_once() {
    let mut env = setup();
    let state = env.get::<Book>(&book());
    assert_eq!((state.disc, state.bids, state.best), (*b"SEALBOOK", 0, 0));
    assert_eq!(env.owner(&book()), Some(ID));
    let mut data = vec![INIT];
    data.extend_from_slice(&[0; 32]);
    let accounts = vec![ws(env.payer.pubkey()), w(book()), r(SYSTEM)];
    assert_err(
        env.send_payer(env.ix(data, accounts)),
        KitError::AlreadyInitialized,
    );
}

#[test]
fn init_with_a_validator_funds_and_delegates_the_book() {
    let mut env = Env::new(ID, program_so!("sealed"));
    env.load_mock_delegation_program();
    let mut data = vec![INIT];
    data.extend_from_slice(&[7; 32]);
    let mut accounts = vec![ws(env.payer.pubkey()), w(book()), r(SYSTEM)];
    // Without the delegation tail a validator cannot be used.
    assert_err(
        env.send_payer(env.ix(data.clone(), accounts.clone())),
        ProgramError::NotEnoughAccountKeys,
    );
    accounts.extend(env.delegation_tail(&book()));
    env.send_payer(env.ix(data, accounts))
        .expect("Init with a validator");
    assert!(env.is_delegated(&book()));
    assert_eq!(env.get::<Book>(&book()).disc, *b"SEALBOOK");
    // Rent for the account itself plus what it sponsors in the rollup.
    let rent = env
        .svm
        .minimum_balance_for_rent_exemption(size_of::<Book>());
    assert_eq!(env.lamports(&book()), rent + sealed::SPONSOR_LAMPORTS);
}

#[test]
fn seal_asks_for_a_private_permission_with_no_members() {
    let mut env = setup();
    let permission = acl::permission_pda_from_permissioned_account(&book());
    let seal =
        |env: &mut Env, accounts: Vec<AccountMeta>| env.send_payer(env.ix(vec![SEAL], accounts));
    let good = vec![
        w(book()),
        w(permission),
        w(MAGIC_VAULT),
        r(MAGIC_PROGRAM),
        r(acl::PERMISSION_PROGRAM_ID),
    ];

    let meta = seal(&mut env, good.clone()).expect("Seal");
    let calls = recorded_calls(&meta, &acl::PERMISSION_PROGRAM_ID);
    assert_eq!(calls.len(), 1);
    // CreateEphemeralPermission (6), private, and not one member.
    assert_eq!(calls[0].data, [6, 0, 0, 0, 0, 0, 0, 0, 1]);
    // payer, permissioned account, permission, vault, magic program. The
    // book is both payer and permissioned account, and signs.
    assert_eq!(
        seen(&calls[0]),
        [
            (book(), true, true),
            (book(), true, true),
            (permission, false, true),
            (MAGIC_VAULT, false, true),
            (MAGIC_PROGRAM, false, false),
        ]
    );

    // Any other account in one of the fixed places is refused.
    for (index, wrong, error) in [
        (1, w(MAGIC_VAULT), KitError::InvalidAccount),
        (2, w(permission), KitError::MagicBlockInvalidAccount),
        (3, r(SYSTEM), KitError::MagicBlockInvalidAccount),
        (4, r(MAGIC_PROGRAM), KitError::MagicBlockInvalidAccount),
    ] {
        let mut bad = good.clone();
        bad[index] = wrong;
        assert_err(seal(&mut env, bad), error);
    }
}

/// A permission's address follows from the account it guards, and this
/// book is a delegated account with a fixed address: anyone can fund the
/// permission's address before `Seal` (`scripts/spike-squat.mjs`). The kit
/// refuses it before the permission program is asked; no nonce helps here.
#[test]
fn seal_refuses_a_permission_address_someone_funded() {
    let mut env = setup();
    let permission = acl::permission_pda_from_permissioned_account(&book());
    env.squat(permission);
    let accounts = vec![
        w(book()),
        w(permission),
        w(MAGIC_VAULT),
        r(MAGIC_PROGRAM),
        r(acl::PERMISSION_PROGRAM_ID),
    ];
    assert_err(
        env.send_payer(env.ix(vec![SEAL], accounts)),
        KitError::AddressTaken,
    );
}

#[test]
fn any_wallet_bids_through_the_program() {
    let mut env = setup();
    let bid = |env: &mut Env, bidder: &Keypair, amount: u64| {
        let mut data = vec![PLACE_BID];
        data.extend_from_slice(&amount.to_le_bytes());
        env.send(
            env.ix(data, vec![rs(bidder.pubkey()), w(book())]),
            &[bidder],
        )
    };
    let alice = env.funded(Keypair::new());
    let bob = env.funded(Keypair::new());
    bid(&mut env, &alice, 70).unwrap();
    bid(&mut env, &bob, 90).unwrap();
    // A tie goes to the earlier bid; a lower bid changes nothing but the count.
    bid(&mut env, &alice, 90).unwrap();
    bid(&mut env, &alice, 10).unwrap();
    let state = env.get::<Book>(&book());
    assert_eq!(
        (state.bids, state.best, state.best_bidder),
        (4, 90, bob.pubkey().to_bytes())
    );

    // Naming a bidder who did not sign is refused.
    let mut data = vec![PLACE_BID];
    data.extend_from_slice(&1_000u64.to_le_bytes());
    let forged = env.ix(data, vec![r(bob.pubkey()), w(book())]);
    assert_err(
        env.send(forged, &[&alice]),
        ProgramError::MissingRequiredSignature,
    );
    assert_eq!(env.get::<Book>(&book()).best, 90);
}

fn schedule_accounts(crank_address: Address) -> Vec<AccountMeta> {
    vec![
        w(book()),
        w(crank_address),
        w(MAGIC_VAULT),
        r(MAGIC_PROGRAM),
        r(HYDRA),
        r(INSTRUCTIONS_SYSVAR),
    ]
}

fn schedule(
    env: &mut Env,
    interval: u64,
    accounts: Vec<AccountMeta>,
) -> Result<TransactionMetadata, String> {
    let mut data = vec![SCHEDULE];
    data.extend_from_slice(&NONCE);
    data.extend_from_slice(&interval.to_le_bytes());
    env.send_payer(env.ix(data, accounts))
}

/// The rollup slot the crank tests run at: far from 0, where a crank due
/// "from slot 0" would run once a slot until it caught up.
const NOW: u64 = 176;

#[test]
fn schedule_creates_one_crank_that_calls_tick() {
    let mut env = setup();
    env.svm.warp_to_slot(NOW);
    let crank_address = crank_at(&NONCE);

    // The wrong crank address, a zero interval or the wrong Hydra program.
    assert_err(
        schedule(&mut env, 20, schedule_accounts(MAGIC_VAULT)),
        KitError::MagicBlockInvalidAccount,
    );
    assert_err(
        schedule(&mut env, 0, schedule_accounts(crank_address)),
        Error::InvalidInstruction,
    );
    let mut wrong_program = schedule_accounts(crank_address);
    wrong_program[4] = r(SYSTEM);
    assert_err(
        schedule(&mut env, 20, wrong_program),
        KitError::MagicBlockInvalidAccount,
    );

    let meta = schedule(&mut env, 20, schedule_accounts(crank_address)).expect("Schedule");
    let calls = recorded_calls(&meta, &HYDRA);
    assert_eq!(calls.len(), 1);
    // Hydra `Create`: discriminator, seed, authority (the book), start slot
    // (one interval from now), interval, remaining (0 = forever), tip,
    // compute limit, then the one scheduled instruction: account count,
    // data length, program, metas (flag 2 = writable), data.
    let mut expected = vec![0u8];
    expected.extend_from_slice(&seed(&NONCE));
    expected.extend_from_slice(book().as_ref());
    for value in [NOW + 20, 20, 0, 0] {
        expected.extend_from_slice(&value.to_le_bytes());
    }
    expected.extend_from_slice(&0u32.to_le_bytes());
    expected.push(2);
    expected.extend_from_slice(&1u16.to_le_bytes());
    expected.extend_from_slice(ID.as_ref());
    expected.push(2);
    expected.extend_from_slice(book().as_ref());
    expected.push(0);
    expected.extend_from_slice(INSTRUCTIONS_SYSVAR.as_ref());
    expected.push(TICK);
    assert_eq!(calls[0].data, expected);
    // sponsor (the book, signing), crank, vault, magic program.
    assert_eq!(
        seen(&calls[0]),
        [
            (book(), true, true),
            (crank_address, false, true),
            (MAGIC_VAULT, false, true),
            (MAGIC_PROGRAM, false, false),
        ]
    );
    assert_eq!(env.get::<Book>(&book()).crank, crank_address.to_bytes());

    // One crank only.
    assert_err(
        schedule(&mut env, 20, schedule_accounts(crank_address)),
        Error::InvalidInstruction,
    );
}

/// What `scripts/spike-squat.mjs` shows on a real rollup, as far as a
/// recorder can: a crank address someone funded is refused before Hydra is
/// asked, and the book keeps no crank; a fresh nonce makes the crank there
/// and the book keeps its address. A nonce of all zeros is refused.
#[test]
fn a_crank_address_someone_funded_is_refused_and_a_fresh_nonce_works() {
    let mut env = setup();
    env.svm.warp_to_slot(NOW);
    let with = |env: &mut Env, nonce: [u8; 8]| {
        let mut data = vec![SCHEDULE];
        data.extend_from_slice(&nonce);
        data.extend_from_slice(&20u64.to_le_bytes());
        env.send_payer(env.ix(data, schedule_accounts(crank_at(&nonce))))
    };
    assert_err(with(&mut env, [0; 8]), KitError::InvalidValue);
    env.squat(crank_at(&NONCE));
    assert_err(with(&mut env, NONCE), KitError::AddressTaken);
    assert_eq!(env.get::<Book>(&book()).crank, [0; 32]);

    let fresh = [4; 8];
    let meta = with(&mut env, fresh).expect("Schedule at a fresh nonce");
    let calls = recorded_calls(&meta, &HYDRA);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].data[1..33], seed(&fresh));
    assert_eq!(&seed(&fresh)[24..], &fresh);
    assert_eq!(calls[0].accounts[1].address, crank_at(&fresh));
    assert_eq!(env.get::<Book>(&book()).crank, crank_at(&fresh).to_bytes());
}

#[test]
fn a_bounded_schedule_carries_its_number_of_runs() {
    let mut env = setup();
    env.svm.warp_to_slot(NOW);
    let crank_address = crank_at(&NONCE);
    let bounded = |env: &mut Env, runs: &[u8]| {
        let mut data = vec![SCHEDULE];
        data.extend_from_slice(&NONCE);
        data.extend_from_slice(&20u64.to_le_bytes());
        data.extend_from_slice(runs);
        env.send_payer(env.ix(data, schedule_accounts(crank_address)))
    };
    // Zero runs would mean forever to Hydra; a short count is not a count.
    assert_err(
        bounded(&mut env, &0u64.to_le_bytes()),
        KitError::InvalidValue,
    );
    assert_err(bounded(&mut env, &[3, 0, 0]), KitError::InvalidInstruction);
    assert_err(bounded(&mut env, &[3; 9]), KitError::InvalidInstruction);
    assert_eq!(env.get::<Book>(&book()).crank, [0; 32], "nothing was set");

    let meta = bounded(&mut env, &3u64.to_le_bytes()).expect("Schedule with a count");
    let calls = recorded_calls(&meta, &HYDRA);
    assert_eq!(calls.len(), 1);
    // The official crate's own `Create` for the same crank, three runs.
    let metas = [
        crank::SchedMeta::writable(book().to_bytes()),
        crank::SchedMeta::readonly(INSTRUCTIONS_SYSVAR.to_bytes()),
    ];
    let args = crank::CreateArgs {
        seed: seed(&NONCE),
        authority: book().to_bytes(),
        start_slot: NOW + 20,
        interval_slots: 20,
        remaining: 3,
        priority_tip: 0,
        cu_limit: 0,
        scheduled: &[crank::ScheduledIx {
            program_id: ID.to_bytes(),
            metas: &metas,
            data: &[TICK],
        }],
    };
    let mut expected = [0u8; crank::SCHEDULE_DATA_MAX];
    let len = args.write_to(&mut expected);
    assert_eq!(calls[0].data, &expected[..len]);
    // The start slot, the interval and the runs left sit after the
    // discriminator, the seed and the authority.
    assert_eq!(calls[0].data[65..73], (NOW + 20).to_le_bytes());
    assert_eq!(calls[0].data[81..89], 3u64.to_le_bytes());
    assert_eq!(
        seen(&calls[0]),
        [
            (book(), true, true),
            (crank_address, false, true),
            (MAGIC_VAULT, false, true),
            (MAGIC_PROGRAM, false, false),
        ]
    );
    assert_eq!(env.get::<Book>(&book()).crank, crank_address.to_bytes());
}

#[test]
fn an_explicit_first_run_is_sent_as_given_but_never_in_the_past() {
    let mut env = setup();
    env.svm.warp_to_slot(NOW);
    let crank_address = crank_at(&NONCE);
    let at = |env: &mut Env, interval: u64, runs: u64, start: u64| {
        let mut data = vec![SCHEDULE];
        data.extend_from_slice(&NONCE);
        for value in [interval, runs, start] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        env.send_payer(env.ix(data, schedule_accounts(crank_address)))
    };
    // A first run already due would be followed by one a slot until the
    // crank caught up.
    assert_err(at(&mut env, 20, 0, NOW - 1), KitError::InvalidValue);
    assert_err(at(&mut env, 20, 0, 0), KitError::InvalidValue);
    assert_eq!(env.get::<Book>(&book()).crank, [0; 32], "nothing was set");

    // Now is allowed, and zero runs is forever here.
    let meta = at(&mut env, 20, 0, NOW).expect("Schedule at a slot");
    let calls = recorded_calls(&meta, &HYDRA);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].data[65..73], NOW.to_le_bytes());
    assert_eq!(calls[0].data[73..81], 20u64.to_le_bytes());
    assert_eq!(calls[0].data[81..89], 0u64.to_le_bytes());
}

#[test]
fn a_first_run_past_the_last_slot_is_refused() {
    let mut env = setup();
    env.svm.warp_to_slot(NOW);
    let crank_address = crank_at(&NONCE);
    assert_err(
        schedule(&mut env, u64::MAX, schedule_accounts(crank_address)),
        KitError::ArithmeticOverflow,
    );
}

fn cancel_accounts(crank_address: Address) -> Vec<AccountMeta> {
    vec![
        w(book()),
        w(crank_address),
        w(MAGIC_VAULT),
        r(MAGIC_PROGRAM),
        r(HYDRA),
    ]
}

#[test]
fn cancel_has_hydra_refund_the_book_and_frees_the_schedule() {
    let mut env = setup();
    env.svm.warp_to_slot(NOW);
    let crank_address = crank_at(&NONCE);
    let cancel =
        |env: &mut Env, accounts: Vec<AccountMeta>| env.send_payer(env.ix(vec![CANCEL], accounts));
    // No crank yet.
    assert_err(
        cancel(&mut env, cancel_accounts(crank_address)),
        KitError::InvalidAccount,
    );
    schedule(&mut env, 20, schedule_accounts(crank_address)).unwrap();
    // The recorder does not create the crank: stage Hydra's account.
    env.install(crank_address, vec![0; 223], HYDRA);

    // Another crank, the wrong vault, Magic or Hydra program.
    for (index, wrong, error) in [
        (1, w(MAGIC_VAULT), KitError::InvalidAccount),
        (2, w(SYSTEM), KitError::MagicBlockInvalidAccount),
        (3, r(SYSTEM), KitError::MagicBlockInvalidAccount),
        (4, r(SYSTEM), KitError::MagicBlockInvalidAccount),
    ] {
        let mut bad = cancel_accounts(crank_address);
        bad[index] = wrong;
        assert_err(cancel(&mut env, bad), error);
    }

    let meta = cancel(&mut env, cancel_accounts(crank_address)).expect("Cancel");
    let calls = recorded_calls(&meta, &HYDRA);
    assert_eq!(calls.len(), 1);
    // Hydra's ephemeral `Cancel` (2): the authority signing, the crank, the
    // refund's recipient (the authority again), the vault, the Magic
    // program, as hydra-api 0.2.2 builds it.
    assert_eq!(calls[0].data, [2]);
    assert_eq!(
        seen(&calls[0]),
        [
            (book(), true, true),
            (crank_address, false, true),
            (book(), true, true),
            (MAGIC_VAULT, false, true),
            (MAGIC_PROGRAM, false, false),
        ]
    );
    assert_eq!(env.get::<Book>(&book()).crank, [0; 32]);

    // Free again: a new crank, and once Hydra has closed it (no account
    // left), Cancel only forgets it.
    schedule(&mut env, 20, schedule_accounts(crank_address)).expect("a new crank");
    env.set_owner(crank_address, SYSTEM);
    let meta = cancel(&mut env, cancel_accounts(crank_address)).expect("forget");
    assert!(recorded_calls(&meta, &HYDRA).is_empty());
    assert_eq!(env.get::<Book>(&book()).crank, [0; 32]);
}

#[test]
fn tick_runs_only_behind_a_trigger_of_its_own_crank() {
    let mut env = setup();
    let crank_address = crank_at(&NONCE);
    schedule(&mut env, 20, schedule_accounts(crank_address)).unwrap();
    let cranker = env.funded(Keypair::new());
    let tick = env.ix(vec![TICK], vec![w(book()), r(INSTRUCTIONS_SYSVAR)]);
    // What Hydra's cranker sends: `Trigger` (1) over the crank, itself and
    // the instructions sysvar, then the scheduled instruction.
    let trigger = |program: Address, crank: Address| Instruction {
        program_id: program,
        accounts: vec![w(crank), ws(cranker.pubkey()), r(INSTRUCTIONS_SYSVAR)],
        data: vec![1],
    };

    // On its own, behind another crank's trigger, or behind a look-alike
    // from another program: refused.
    assert_err(env.send(tick.clone(), &[&cranker]), Error::Unauthorized);
    assert_err(
        env.send_all(&[trigger(HYDRA, MAGIC_VAULT), tick.clone()], &[&cranker]),
        Error::Unauthorized,
    );
    env.load_recorder(Address::new_from_array([77; 32]));
    assert_err(
        env.send_all(
            &[
                trigger(Address::new_from_array([77; 32]), crank_address),
                tick.clone(),
            ],
            &[&cranker],
        ),
        Error::Unauthorized,
    );
    // Not directly behind the trigger: the crank schedules one instruction.
    assert_err(
        env.send_all(
            &[trigger(HYDRA, crank_address), tick.clone(), tick.clone()],
            &[&cranker],
        ),
        Error::Unauthorized,
    );
    assert_eq!(env.get::<Book>(&book()).ticks, 0);

    env.send_all(&[trigger(HYDRA, crank_address), tick.clone()], &[&cranker])
        .expect("Tick behind its crank");
    env.send_all(&[trigger(HYDRA, crank_address), tick], &[&cranker])
        .unwrap();
    assert_eq!(env.get::<Book>(&book()).ticks, 2);
}

#[test]
fn draw_requests_randomness_signed_by_the_program_identity() {
    let mut env = setup();
    let identity = Address::new_from_array(PROGRAM_IDENTITY.0);
    assert_eq!(
        identity,
        Address::find_program_address(&[b"identity"], &ID).0,
        "the compile-time PDA is the real one"
    );
    let queue = vrf::DEFAULT_EPHEMERAL_QUEUE;
    let slot_hashes = Address::new_from_array([9; 32]);
    let payer = env.payer.pubkey();
    let mut data = vec![DRAW];
    data.extend_from_slice(&[5; 32]);
    let accounts = vec![
        ws(payer),
        r(book()),
        r(identity),
        w(queue),
        r(SYSTEM),
        r(slot_hashes),
        r(vrf::VRF_PROGRAM_ID),
    ];
    let meta = env
        .send_payer(env.ix(data.clone(), accounts.clone()))
        .expect("Draw");
    let calls = recorded_calls(&meta, &vrf::VRF_PROGRAM_ID);
    assert_eq!(calls.len(), 1);
    // The scoped request (10), then borsh: caller seed, callback program,
    // callback discriminator, callback accounts (address, signer,
    // writable), callback args.
    let mut expected = vec![10u8, 0, 0, 0, 0, 0, 0, 0];
    expected.extend_from_slice(&[5; 32]);
    expected.extend_from_slice(ID.as_ref());
    expected.extend_from_slice(&1u32.to_le_bytes());
    expected.push(ON_DRAW);
    expected.extend_from_slice(&1u32.to_le_bytes());
    expected.extend_from_slice(book().as_ref());
    expected.extend_from_slice(&[0, 1]);
    expected.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(calls[0].data, expected);
    assert_eq!(
        seen(&calls[0]),
        [
            (payer, true, true),
            (identity, true, false),
            (queue, false, true),
            (SYSTEM, false, false),
            (slot_hashes, false, false),
        ]
    );

    // Some other account as the identity or the VRF program is refused.
    for (index, wrong) in [(2, r(book())), (6, r(SYSTEM))] {
        let mut bad = accounts.clone();
        bad[index] = wrong;
        assert_err(
            env.send_payer(env.ix(data.clone(), bad)),
            KitError::InvalidAccount,
        );
    }
}

#[test]
fn only_the_vrf_program_can_deliver_randomness() {
    let mut env = setup();
    let mut data = vec![ON_DRAW];
    data.extend_from_slice(&[42; 32]);
    // The VRF program's signer for this program: its address is known, but
    // only the VRF program can sign for it.
    let vrf_signer = sealed::VRF_CALLBACK_SIGNER;
    assert_eq!(
        vrf_signer,
        Address::find_program_address(&[b"identity", ID.as_ref()], &vrf::VRF_PROGRAM_ID).0
    );
    let unsigned = env.ix(data.clone(), vec![r(vrf_signer), w(book())]);
    assert_err(env.send_payer(unsigned), Error::Unauthorized);
    let impostor = env.ix(data, vec![rs(env.payer.pubkey()), w(book())]);
    assert_err(env.send_payer(impostor), Error::Unauthorized);
    assert_eq!(env.get::<Book>(&book()).randomness, [0; 32]);
}

fn custodian() -> Address {
    Address::find_program_address(&[CUSTODY_SEED], &ID).0
}

/// The CPI each token instruction makes, with a recorder at the ephemeral
/// token program. Where the kit re-exports the official builder the bytes
/// below are the official crate's; where the kit builds the call itself
/// (`DelegateEphemeralAta`, `WithdrawSplTokens`) they are what the program
/// in ephemeral-validator 2.0.3 accepted on the local private rollup
/// (`scripts/spike-espl.mjs`, the custodian's path, 11 Dec 2026).
fn token_call(env: &mut Env, data: Vec<u8>, accounts: Vec<AccountMeta>) -> MagicCall {
    let meta = env
        .send_payer(env.ix(data, accounts))
        .expect("token instruction");
    let calls = recorded_calls(&meta, &spl::ESPL_TOKEN_PROGRAM_ID);
    assert_eq!(calls.len(), 1);
    calls[0].clone()
}

#[test]
fn open_token_account_opens_the_custodians() {
    let mut env = setup();
    let payer = env.payer.pubkey();
    let (eata, mint) = (
        Address::new_from_array([31; 32]),
        Address::new_from_array([32; 32]),
    );
    let accounts = vec![
        ws(payer),
        r(custodian()),
        w(eata),
        r(mint),
        r(SYSTEM),
        r(spl::ESPL_TOKEN_PROGRAM_ID),
    ];
    let call = token_call(&mut env, vec![OPEN_TOKEN_ACCOUNT], accounts.clone());
    // Official: InitializeEphemeralAta (0) over account, payer, user, mint,
    // system.
    assert_eq!(call.data, [0]);
    assert_eq!(
        seen(&call),
        [
            (eata, false, true),
            (payer, true, true),
            (custodian(), false, false),
            (mint, false, false),
            (SYSTEM, false, false),
        ]
    );
    for (index, wrong) in [(1, r(book())), (5, r(SYSTEM))] {
        let mut bad = accounts.clone();
        bad[index] = wrong;
        assert_err(
            env.send_payer(env.ix(vec![OPEN_TOKEN_ACCOUNT], bad)),
            KitError::InvalidAccount,
        );
    }
}

#[test]
fn delegate_token_account_passes_the_payer_writable() {
    let mut env = setup();
    let payer = env.payer.pubkey();
    let eata = Address::new_from_array([31; 32]);
    let [buffer, record, metadata] = [41, 42, 43].map(|b| Address::new_from_array([b; 32]));
    let validator = [7u8; 32];
    let mut data = vec![DELEGATE_TOKEN_ACCOUNT];
    data.extend_from_slice(&validator);
    let accounts = vec![
        ws(payer),
        w(eata),
        r(spl::ESPL_TOKEN_PROGRAM_ID),
        w(buffer),
        w(record),
        w(metadata),
        r(DELEGATION_PROGRAM),
        r(SYSTEM),
    ];
    let call = token_call(&mut env, data.clone(), accounts.clone());
    // Deployed: DelegateEphemeralAta (4) and the validator, the payer
    // writable (the official builder passes it read-only).
    let mut expected = vec![4u8];
    expected.extend_from_slice(&validator);
    assert_eq!(call.data, expected);
    assert_eq!(
        seen(&call),
        [
            (payer, true, true),
            (eata, false, true),
            (spl::ESPL_TOKEN_PROGRAM_ID, false, false),
            (buffer, false, true),
            (record, false, true),
            (metadata, false, true),
            (DELEGATION_PROGRAM, false, false),
            (SYSTEM, false, false),
        ]
    );
    let mut bad = accounts;
    bad[2] = r(SYSTEM);
    assert_err(env.send_payer(env.ix(data, bad)), KitError::InvalidAccount);
}

#[test]
fn release_token_account_is_signed_by_the_custodian() {
    let mut env = setup();
    let (token_account, eata) = (
        Address::new_from_array([33; 32]),
        Address::new_from_array([31; 32]),
    );
    let accounts = vec![
        r(custodian()),
        w(token_account),
        r(eata),
        w(MAGIC_CONTEXT),
        r(MAGIC_PROGRAM),
        r(spl::ESPL_TOKEN_PROGRAM_ID),
    ];
    let call = token_call(&mut env, vec![RELEASE_TOKEN_ACCOUNT], accounts.clone());
    // Official: UndelegateEphemeralAta (5), its first account the eata's
    // owner, signing.
    assert_eq!(call.data, [5]);
    assert_eq!(
        seen(&call),
        [
            (custodian(), true, false),
            (token_account, false, true),
            (eata, false, false),
            (MAGIC_CONTEXT, false, true),
            (MAGIC_PROGRAM, false, false),
        ]
    );
    for (index, wrong) in [(0, r(book())), (5, r(SYSTEM))] {
        let mut bad = accounts.clone();
        bad[index] = wrong;
        assert_err(
            env.send_payer(env.ix(vec![RELEASE_TOKEN_ACCOUNT], bad)),
            KitError::InvalidAccount,
        );
    }
}

#[test]
fn withdraw_tokens_puts_the_owner_first() {
    let mut env = setup();
    let [eata, vault, mint, vault_ata, destination] =
        [31, 34, 32, 35, 36].map(|b| Address::new_from_array([b; 32]));
    let mut data = vec![WITHDRAW_TOKENS];
    data.extend_from_slice(&320u64.to_le_bytes());
    let accounts = vec![
        r(custodian()),
        w(eata),
        r(vault),
        r(mint),
        w(vault_ata),
        w(destination),
        r(TOKEN_PROGRAM),
        r(spl::ESPL_TOKEN_PROGRAM_ID),
    ];
    let call = token_call(&mut env, data.clone(), accounts.clone());
    // Deployed: WithdrawSplTokens (3) and the amount, the owner first and
    // signing (the official builder puts it sixth).
    let mut expected = vec![3u8];
    expected.extend_from_slice(&320u64.to_le_bytes());
    assert_eq!(call.data, expected);
    assert_eq!(
        seen(&call),
        [
            (custodian(), true, false),
            (eata, false, true),
            (vault, false, false),
            (mint, false, false),
            (vault_ata, false, true),
            (destination, false, true),
            (TOKEN_PROGRAM, false, false),
        ]
    );
    for (index, wrong) in [(0, r(book())), (7, r(SYSTEM))] {
        let mut bad = accounts.clone();
        bad[index] = wrong;
        assert_err(
            env.send_payer(env.ix(data.clone(), bad)),
            KitError::InvalidAccount,
        );
    }
}

#[test]
fn close_token_account_is_signed_by_the_custodian() {
    let mut env = setup();
    let [eata, recipient] = [31, 37].map(|b| Address::new_from_array([b; 32]));
    let accounts = vec![
        r(custodian()),
        w(eata),
        w(recipient),
        r(spl::ESPL_TOKEN_PROGRAM_ID),
    ];
    let call = token_call(&mut env, vec![CLOSE_TOKEN_ACCOUNT], accounts.clone());
    // Deployed: CloseEphemeralAta (10), the owner signing, then the eata
    // and the rent's recipient (the official builder has the owner
    // read-only and a payer signing third).
    assert_eq!(call.data, [10]);
    assert_eq!(
        seen(&call),
        [
            (custodian(), true, false),
            (eata, false, true),
            (recipient, false, true),
        ]
    );
    for (index, wrong) in [(0, r(book())), (3, r(SYSTEM))] {
        let mut bad = accounts.clone();
        bad[index] = wrong;
        assert_err(
            env.send_payer(env.ix(vec![CLOSE_TOKEN_ACCOUNT], bad)),
            KitError::InvalidAccount,
        );
    }
}

#[test]
fn unknown_instructions_are_refused() {
    let mut env = setup();
    for data in [vec![], vec![13], vec![99], vec![255]] {
        let ix = env.ix(data, vec![w(book())]);
        assert_err(env.send_payer(ix), Error::InvalidInstruction);
    }
}
