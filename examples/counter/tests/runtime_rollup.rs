#![cfg(feature = "runtime-tests")]
//! Rollup mode in LiteSVM: delegate on create, commit with an action,
//! commit and undelegate, the undelegate callback, the ephemeral board.
//!
//! LiteSVM has neither a rollup nor the Magic program, so:
//!
//! * Delegation runs against the REAL delegation program when its binary is
//!   found (`DLP_SO`, or `target/deploy/dlp.so` here or in rollup-kit), and
//!   those tests print a notice and pass when it is not. The same checks
//!   run against the mock delegation program, always.
//! * Commits and ephemeral accounts go to the mock Magic program, which
//!   records what it was sent. Each recorded call is compared with the
//!   official crate's own serialisation.
//! * The test moves accounts between the rollup's view and mainnet's
//!   (`enter_rollup`, `leave_rollup`) and runs the scheduled action itself.
//!
//! None of this shows what a real rollup does with a scheduled intent.

mod common;
use common::*;
use rollup_kit::magicblock::{
    encode_commit_indices, fee_vault_address, ACTION_COMPUTE_UNITS, ACTION_ESCROW_INDEX,
};
use rollup_kit::pinocchio::error::ProgramError;
use rollup_kit_test::magic::args::{
    ActionArgs, BaseActionArgs, CommitAndUndelegateArgs, CommitTypeArgs, MagicIntentBundleArgs,
    ShortAccountMeta, UndelegateTypeArgs,
};

#[derive(Clone, Copy, PartialEq)]
enum Dlp {
    Real,
    Mock,
}

/// The program, a delegation program and the mock Magic program; nothing
/// initialised. `None` when the real binary is asked for and missing.
fn world(dlp: Dlp) -> Option<World> {
    let mut world = World::new();
    match dlp {
        Dlp::Real => {
            if !world.env.load_delegation_program() {
                eprintln!(
                    "skipped: no delegation program binary (set DLP_SO, see rollup-kit README)"
                );
                return None;
            }
        }
        Dlp::Mock => world.env.load_mock_delegation_program(),
    }
    world.env.load_mock_magic_program();
    Some(world)
}

fn buffer_of(account: &Address) -> Address {
    pda(&[b"buffer", account.as_ref()])
}

fn pk(address: &Address) -> magic::Pubkey {
    magic::Pubkey::new_from_array(address.to_bytes())
}

fn schedule(bundle: MagicIntentBundleArgs) -> Vec<u8> {
    bincode::serialize(&MagicBlockInstruction::ScheduleIntentBundle(bundle)).unwrap()
}

/// What the Magic program must see as accounts 0..3 of every commit.
fn assert_commit_accounts(call: &MagicCall) {
    let [payer, context, vault, ..] = &call.accounts[..] else {
        panic!("a commit has at least three accounts");
    };
    assert_eq!(
        (
            payer.address,
            payer.is_signer,
            payer.is_writable,
            payer.owner
        ),
        (sponsor(), true, true, ID),
        "the sponsor signs and pays, as the rollup shows it"
    );
    assert_eq!(
        (context.address, context.is_writable),
        (MAGIC_CONTEXT, true)
    );
    assert_eq!(
        (vault.address, vault.is_writable),
        (fee_vault_address(&VALIDATOR), true)
    );
}

fn creation_delegates(dlp: Dlp) {
    let Some(mut world) = world(dlp) else { return };
    let admin = world.admin();
    let before = world.env.lamports(&admin);
    world.init(VALIDATOR).expect("Init in rollup mode");
    assert!(
        world.env.is_delegated(&sponsor()),
        "the sponsor is delegated"
    );
    assert_eq!(
        world.env.owner(&config()),
        Some(ID),
        "the config stays on mainnet"
    );
    assert!(
        !world.env.exists(&buffer_of(&sponsor())),
        "the buffer's lamports went back to the payer"
    );
    // The payer paid rent for two small accounts and the delegation
    // records, and nothing more.
    let spent = before - world.env.lamports(&admin);
    assert!(spent < 20_000_000, "spent {spent} lamports");
    // Delegation keeps the account's bytes.
    let state = world.env.get::<Config>(&config());
    assert_eq!(state.validator, VALIDATOR);
    let s = world.env.get::<Sponsor>(&sponsor());
    assert_eq!((s.disc, s.version, s.commits), (*b"CTRSPNSR", 1, 0));

    let alice = world.user(11);
    let a = alice.pubkey();
    assert!(world.env.is_delegated(&counter(&a)));
    assert!(!world.env.exists(&buffer_of(&counter(&a))));
    assert_eq!(
        world.env.owner(&tally(&a)),
        Some(ID),
        "the tally stays on mainnet"
    );
    assert_eq!(world.env.get::<Counter>(&counter(&a)).owner, a.to_bytes());
    // A second Open cannot take over a delegated counter.
    assert_err(world.open(&alice), KitError::AlreadyInitialized);
}

#[test]
fn creation_delegates_against_the_real_delegation_program() {
    creation_delegates(Dlp::Real);
}

#[test]
fn creation_delegates_against_the_mock_delegation_program() {
    creation_delegates(Dlp::Mock);
}

fn delegation_refusals(dlp: Dlp) {
    let Some(mut world) = world(dlp) else { return };
    world.init(VALIDATOR).unwrap();
    let alice = world.env.funded(Keypair::new_from_array([11; 32]));
    let a = alice.pubkey();
    let head = [ws(a), r(config()), w(counter(&a)), w(tally(&a)), r(SYSTEM)];
    let tail = world.env.delegation_tail(&counter(&a));
    let send = |world: &mut World, tail: Vec<AccountMeta>| {
        let accounts = head.iter().cloned().chain(tail).collect();
        world
            .env
            .send(world.env.ix(vec![OPEN], accounts), &[&alice])
    };

    // No tail at all, or a short one.
    assert_err(send(&mut world, vec![]), ProgramError::NotEnoughAccountKeys);
    assert_err(
        send(&mut world, tail[..4].to_vec()),
        ProgramError::NotEnoughAccountKeys,
    );
    // Some other account as the buffer, the delegation program or this program.
    for (index, wrong) in [(0, w(tally(&a))), (3, r(SYSTEM)), (4, r(SYSTEM))] {
        let mut bad = tail.clone();
        bad[index] = wrong;
        assert_err(send(&mut world, bad), KitError::MagicBlockInvalidAccount);
    }
    // Nothing was left behind by the refused attempts.
    assert!(!world.env.exists(&counter(&a)) && !world.env.exists(&tally(&a)));
    send(&mut world, tail).expect("Open with the right tail");
    assert!(world.env.is_delegated(&counter(&a)));
}

#[test]
fn a_wrong_delegation_tail_is_refused_real() {
    delegation_refusals(Dlp::Real);
}

#[test]
fn a_wrong_delegation_tail_is_refused_mock() {
    delegation_refusals(Dlp::Mock);
}

/// Init, a board and one counter in rollup mode, the delegated accounts
/// shown as the rollup shows them, and a fresh reference.
fn in_rollup(dlp: Dlp) -> Option<(World, Keypair)> {
    let mut world = world(dlp)?;
    world.init(VALIDATOR).unwrap();
    let alice = world.user(11);
    world
        .env
        .enter_rollup(&[sponsor(), counter(&alice.pubkey())]);
    world.init_board().expect("InitBoard in rollup mode");
    world.post(10_000);
    Some((world, alice))
}

#[test]
fn mainnet_cannot_write_a_delegated_counter() {
    let Some(mut world) = world(Dlp::Mock) else {
        return;
    };
    world.init(VALIDATOR).unwrap();
    let alice = world.user(11);
    let a = alice.pubkey();
    // Still the mainnet view: the delegation program holds the counter.
    assert_err(world.bump(&alice, &a, 1, None), KitError::InvalidAccount);
    assert_err(world.settle(&alice), KitError::InvalidAccount);
    assert_err(world.release(&alice), KitError::InvalidAccount);
    assert_err(world.close(&alice), KitError::InvalidAccount);
    // Record may read the committed copy.
    world.record(&a).unwrap();
}

#[test]
fn the_board_is_an_ephemeral_account_in_rollup_mode() {
    let Some(mut world) = world(Dlp::Mock) else {
        return;
    };
    world.init(VALIDATOR).unwrap();
    world.env.enter_rollup(&[sponsor()]);
    let meta = world.init_board().expect("InitBoard in rollup mode");
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].instruction(),
        MagicBlockInstruction::CreateEphemeralAccount {
            data_len: size_of::<Board>() as u32
        }
    );
    let seen: Vec<_> = calls[0]
        .accounts
        .iter()
        .map(|a| (a.address, a.is_signer, a.is_writable))
        .collect();
    assert_eq!(
        seen,
        [
            (sponsor(), true, true),
            (board(), true, true),
            (MAGIC_VAULT, false, true)
        ]
    );
    assert_eq!(world.env.owner(&board()), Some(ID));
    assert_eq!(world.env.data(&board()).len(), size_of::<Board>());
    assert_eq!(world.board_nonce(), NONCE, "the sponsor keeps the nonce");
    assert_err(world.init_board(), KitError::AlreadyInitialized);

    // The reference works as in local mode.
    world.post(10_000);
    assert_eq!(world.env.get::<Board>(&board()).slot.value, 10_000);

    // Closing asks the Magic program to close it and refund the sponsor.
    let admin = world.env.payer.insecure_clone();
    let meta = world.close_board_as(&admin).unwrap();
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].instruction(),
        MagicBlockInstruction::CloseEphemeralAccount
    );
    let seen: Vec<_> = calls[0]
        .accounts
        .iter()
        .map(|a| (a.address, a.is_signer, a.is_writable))
        .collect();
    assert_eq!(
        seen,
        [
            (sponsor(), true, true),
            (board(), false, true),
            (MAGIC_VAULT, false, true)
        ]
    );
}

#[test]
fn ephemeral_calls_need_the_real_vault_and_the_magic_program() {
    let Some(mut world) = world(Dlp::Mock) else {
        return;
    };
    world.init(VALIDATOR).unwrap();
    world.env.enter_rollup(&[sponsor()]);
    world.env.stage_ephemeral(board(), size_of::<Board>());
    let create = |world: &mut World, vault: AccountMeta, magic: AccountMeta| {
        let accounts = vec![
            ws(world.admin()),
            r(config()),
            w(sponsor()),
            w(board()),
            r(SYSTEM),
            vault,
            magic,
        ];
        let mut data = vec![INIT_BOARD];
        data.extend_from_slice(&NONCE);
        world.env.send_payer(world.env.ix(data, accounts))
    };
    assert_err(
        create(&mut world, w(tally(&SYSTEM)), r(MAGIC_PROGRAM)),
        KitError::MagicBlockInvalidAccount,
    );
    assert_err(
        create(&mut world, w(MAGIC_VAULT), r(SYSTEM)),
        KitError::MagicBlockInvalidAccount,
    );
    create(&mut world, w(MAGIC_VAULT), r(MAGIC_PROGRAM)).expect("InitBoard");

    let close = |world: &mut World, vault: AccountMeta, magic: AccountMeta| {
        let accounts = vec![
            ws(world.admin()),
            r(config()),
            w(sponsor()),
            w(board()),
            vault,
            magic,
        ];
        world
            .env
            .send_payer(world.env.ix(vec![CLOSE_BOARD], accounts))
    };
    assert_err(
        close(&mut world, w(tally(&SYSTEM)), r(MAGIC_PROGRAM)),
        KitError::MagicBlockInvalidAccount,
    );
    assert_err(
        close(&mut world, w(MAGIC_VAULT), r(SYSTEM)),
        KitError::MagicBlockInvalidAccount,
    );
    close(&mut world, w(MAGIC_VAULT), r(MAGIC_PROGRAM)).expect("CloseBoard");
}

/// What `scripts/spike-squat.mjs` shows on a real rollup, as far as the
/// mock can: an address someone funded is refused before the Magic program
/// is asked, and nothing changes; a fresh nonce makes the board, and every
/// reader finds it through the sponsor.
#[test]
fn a_board_address_someone_funded_is_refused_and_a_fresh_nonce_works() {
    let Some(mut world) = world(Dlp::Mock) else {
        return;
    };
    world.init(VALIDATOR).unwrap();
    let alice = world.user(11);
    world
        .env
        .enter_rollup(&[sponsor(), counter(&alice.pubkey())]);
    world.env.squat(board());
    assert_err(world.init_board(), KitError::AddressTaken);
    assert_eq!(world.board_nonce(), [0; 8]);
    assert_eq!(
        world.env.owner(&board()),
        Some(SYSTEM),
        "the stranger's lamports stay"
    );

    let fresh = [5; 8];
    let meta = world
        .init_board_at(fresh)
        .expect("InitBoard at a fresh nonce");
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].accounts[1].address, board_at(&fresh));
    assert_eq!(world.board_nonce(), fresh);
    world.post(10_000);
    assert_eq!(world.env.get::<Board>(&board_at(&fresh)).slot.value, 10_000);
    world.bump(&alice, &alice.pubkey(), 2, None).unwrap();
    assert_eq!(world.count(&alice.pubkey()), 2);

    // A board at another nonce is refused, even a real one: the mock
    // leaves a closed board in place, and the sponsor names the next.
    let admin = world.env.payer.insecure_clone();
    world.close_board_as(&admin).unwrap();
    world.init_board_at([6; 8]).unwrap();
    world.post(10_000);
    let a = alice.pubkey();
    let mut data = vec![BUMP];
    data.extend_from_slice(&1u64.to_le_bytes());
    let stale = world.env.ix(
        data,
        vec![rs(a), w(counter(&a)), r(sponsor()), r(board_at(&fresh))],
    );
    assert_eq!(world.env.get::<Board>(&board_at(&fresh)).disc, *b"CTRBOARD");
    assert_err(world.env.send(stale, &[&alice]), KitError::InvalidAccount);
    world.bump(&alice, &a, 1, None).unwrap();
    assert_eq!(world.count(&a), 3);
}

/// Bump, settle with the action, checkpoint and release. Returns the world
/// with the counter back in mainnet's view, released but still held by the
/// delegation program.
fn settle_and_release(dlp: Dlp) -> Option<(World, Keypair)> {
    let (mut world, alice) = in_rollup(dlp)?;
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();

    // Settle: one commit of the counter with one action.
    let meta = world.settle(&alice).expect("Settle in rollup mode");
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_commit_accounts(call);
    assert_eq!(call.accounts.len(), 4);
    let member = &call.accounts[3];
    assert_eq!(
        (member.address, member.is_writable, member.owner),
        (counter(&a), true, ID)
    );
    let expected = schedule(MagicIntentBundleArgs {
        commit: Some(CommitTypeArgs::WithBaseActions {
            committed_accounts: vec![3],
            base_actions: vec![BaseActionArgs {
                args: ActionArgs {
                    escrow_index: ACTION_ESCROW_INDEX,
                    data: vec![RECORD],
                },
                compute_units: ACTION_COMPUTE_UNITS,
                escrow_authority: 0,
                destination_program: pk(&ID),
                accounts: vec![
                    ShortAccountMeta {
                        pubkey: pk(&counter(&a)),
                        is_writable: false,
                    },
                    ShortAccountMeta {
                        pubkey: pk(&tally(&a)),
                        is_writable: true,
                    },
                ],
            }],
        }),
        ..Default::default()
    });
    assert_eq!(call.data, expected, "the bytes the official crate writes");
    assert_eq!(call.committed(), [counter(&a)]);
    // The scheduled action is the instruction a client would build.
    assert_eq!(call.actions(), [world.record_ix(&a)]);

    // Nothing reaches the tally until the action runs on mainnet.
    assert_eq!(world.recorded(&a), 0);
    world.env.leave_rollup(&[counter(&a)]);
    world.env.run_actions(call).expect("the scheduled action");
    assert_eq!(world.recorded(&a), 5);
    // The action is not atomic with the commit: a second run, by the
    // validator or by anyone, changes nothing.
    world.env.run_actions(call).unwrap();
    world.record(&a).unwrap();
    let state = world.env.get::<Tally>(&tally(&a));
    assert_eq!((state.recorded, state.records), (5, 1));

    // Checkpoint: the counter and the sponsor itself, in one intent.
    world.env.enter_rollup(&[counter(&a)]);
    let admin = world.env.payer.insecure_clone();
    let meta = world.checkpoint_as(&admin, &a).unwrap();
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    assert_commit_accounts(&calls[0]);
    let (data, len) = encode_commit_indices(&[3, 0]).unwrap();
    assert_eq!(calls[0].data, &data[..len]);
    assert_eq!(
        (calls[0].accounts.len(), calls[0].committed()),
        (4, vec![counter(&a), sponsor()])
    );

    // Release: commit and undelegate the counter.
    let meta = world.release(&alice).expect("Release in rollup mode");
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    assert_commit_accounts(&calls[0]);
    assert_eq!(
        calls[0].data,
        schedule(MagicIntentBundleArgs {
            commit_and_undelegate: Some(CommitAndUndelegateArgs {
                commit_type: CommitTypeArgs::Standalone(vec![3]),
                undelegate_type: UndelegateTypeArgs::Standalone,
            }),
            ..Default::default()
        })
    );
    assert_eq!(calls[0].undelegated(), [counter(&a)]);
    assert!(calls[0].committed().is_empty() && calls[0].actions().is_empty());
    assert_eq!(
        world.env.get::<Sponsor>(&sponsor()).commits,
        3,
        "one each for Settle, Checkpoint (two accounts, one intent) and Release"
    );

    world.env.leave_rollup(&[counter(&a)]);
    Some((world, alice))
}

#[test]
fn settle_checkpoint_and_release_with_the_real_delegation_program() {
    settle_and_release(Dlp::Real);
}

#[test]
fn the_whole_life_of_a_counter() {
    let Some((mut world, alice)) = settle_and_release(Dlp::Mock) else {
        return;
    };
    let a = alice.pubkey();
    // Released in the rollup, but mainnet has not handed it back yet.
    assert_err(world.close(&alice), KitError::InvalidAccount);

    // The delegation program undelegates: it calls back into the program,
    // which takes the account back with the committed bytes.
    let committed = world.env.data(&counter(&a));
    world
        .env
        .mock_undelegate(&counter(&a), &[COUNTER_SEED, a.as_ref()])
        .expect("the undelegate callback");
    assert_eq!(world.env.owner(&counter(&a)), Some(ID));
    assert_eq!(world.env.data(&counter(&a)), committed);
    let state = world.env.get::<Counter>(&counter(&a));
    assert_eq!(
        (state.count, state.settled, state.owner),
        (5, 5, a.to_bytes())
    );

    let rent = world.env.lamports(&counter(&a)) + world.env.lamports(&tally(&a));
    let before = world.env.lamports(&a);
    world.close(&alice).expect("Close on mainnet");
    assert!(!world.env.exists(&counter(&a)) && !world.env.exists(&tally(&a)));
    assert_eq!(world.env.lamports(&a), before + rent - 5_000);
}

#[test]
fn the_callback_refuses_seeds_of_another_account() {
    let Some((mut world, alice)) = settle_and_release(Dlp::Mock) else {
        return;
    };
    let a = alice.pubkey();
    let b = [12u8; 32];
    for seeds in [
        vec![COUNTER_SEED, &b[..]],
        vec![TALLY_SEED, a.as_ref()],
        vec![COUNTER_SEED],
    ] {
        assert_err(
            world.env.mock_undelegate(&counter(&a), &seeds),
            KitError::MagicBlockInvalidAccount,
        );
    }
    assert!(world.env.is_delegated(&counter(&a)), "still delegated");
}

#[test]
fn a_dropped_action_is_recovered_by_anyone() {
    let Some((mut world, alice)) = in_rollup(Dlp::Mock) else {
        return;
    };
    let a = alice.pubkey();
    world.bump(&alice, &a, 9, None).unwrap();
    world.settle(&alice).unwrap();
    // The commit lands on mainnet; the action never runs.
    world.env.leave_rollup(&[counter(&a)]);
    assert_eq!(world.recorded(&a), 0);
    let stranger = world.env.funded(Keypair::new());
    let ix = world.record_ix(&a);
    world.env.send(ix, &[&stranger]).unwrap();
    assert_eq!(world.recorded(&a), 9);
}

/// One `Record` action for `owner`'s counter, as the official crate
/// writes it.
fn record_action(owner: &Address) -> BaseActionArgs {
    BaseActionArgs {
        args: ActionArgs {
            escrow_index: ACTION_ESCROW_INDEX,
            data: vec![RECORD],
        },
        compute_units: ACTION_COMPUTE_UNITS,
        escrow_authority: 0,
        destination_program: pk(&ID),
        accounts: vec![
            ShortAccountMeta {
                pubkey: pk(&counter(owner)),
                is_writable: false,
            },
            ShortAccountMeta {
                pubkey: pk(&tally(owner)),
                is_writable: true,
            },
        ],
    }
}

#[test]
fn exit_commits_undelegates_and_records_once_the_counter_is_back() {
    let Some((mut world, alice)) = in_rollup(Dlp::Mock) else {
        return;
    };
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    // A session key cannot exit, nor anyone else.
    let mallory = world.env.funded(Keypair::new());
    assert_err(world.exit_as(&mallory, &a), KitError::InvalidAccount);

    let meta = world.exit(&alice).expect("Exit in rollup mode");
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_commit_accounts(call);
    assert_eq!(call.accounts.len(), 4);
    let member = &call.accounts[3];
    assert_eq!(
        (member.address, member.is_writable, member.owner),
        (counter(&a), true, ID)
    );
    assert_eq!(
        call.data,
        schedule(MagicIntentBundleArgs {
            commit_and_undelegate: Some(CommitAndUndelegateArgs {
                commit_type: CommitTypeArgs::Standalone(vec![3]),
                undelegate_type: UndelegateTypeArgs::WithBaseActions {
                    base_actions: vec![record_action(&a)],
                },
            }),
            ..Default::default()
        }),
        "the bytes the official crate writes"
    );
    assert_eq!(call.undelegated(), [counter(&a)]);
    assert!(call.committed().is_empty());
    assert_eq!(call.actions(), [world.record_ix(&a)]);
    assert_eq!(world.env.get::<Sponsor>(&sponsor()).commits, 1);

    // Mainnet: the commit lands, the delegation program hands the counter
    // back, then the action runs. Until then nothing is recorded and the
    // counter cannot be closed.
    world.env.leave_rollup(&[counter(&a)]);
    assert_eq!(world.recorded(&a), 0);
    assert_err(world.close(&alice), KitError::InvalidAccount);
    world
        .env
        .mock_undelegate(&counter(&a), &[COUNTER_SEED, a.as_ref()])
        .expect("the undelegate callback");
    assert_err(world.close(&alice), Error::NotSettled);
    world.env.run_actions(call).expect("the scheduled action");
    let state = world.env.get::<Tally>(&tally(&a));
    assert_eq!((state.recorded, state.records), (5, 1));
    world.close(&alice).expect("Close on mainnet");
    assert!(!world.env.exists(&counter(&a)) && !world.env.exists(&tally(&a)));
}

#[test]
fn a_wrong_commit_tail_is_refused_on_exit() {
    let Some((mut world, alice)) = in_rollup(Dlp::Mock) else {
        return;
    };
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    let mut accounts = vec![
        rs(a),
        r(config()),
        w(counter(&a)),
        w(sponsor()),
        r(tally(&a)),
    ];
    accounts.extend(commit_tail(&[8; 32]));
    let ix = world.env.ix(vec![EXIT], accounts);
    assert_err(
        world.env.send(ix, &[&alice]),
        KitError::MagicBlockInvalidAccount,
    );
    assert_eq!(world.env.get::<Counter>(&counter(&a)).settled, 0);
    assert_eq!(world.env.get::<Sponsor>(&sponsor()).commits, 0);
}

/// Chit's case: the account that pays for the commit is the account the
/// commit names, so it appears twice in the call (as the payer at 0 and as
/// the committed account at 3).
#[test]
fn the_fee_payer_commits_itself_with_an_action() {
    let Some((mut world, alice)) = in_rollup(Dlp::Mock) else {
        return;
    };
    let a = alice.pubkey();
    world.bump(&alice, &a, 9, None).unwrap();
    world.settle(&alice).unwrap();
    // The commit lands on mainnet; its action never runs.
    world.env.leave_rollup(&[counter(&a)]);
    assert_eq!(world.recorded(&a), 0);

    // Only the admin spends the sponsor's commits.
    assert_err(world.resend_as(&alice, &a), Error::Unauthorized);
    let admin = world.env.payer.insecure_clone();
    let meta = world.resend_as(&admin, &a).expect("Resend in rollup mode");
    let calls = magic_calls(&meta);
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_commit_accounts(call);
    assert_eq!(call.accounts.len(), 4);
    // The same account again. The runtime gives every mention of an
    // account the strongest role any mention has, so it signs here too.
    assert_eq!(call.accounts[3], call.accounts[0]);
    assert_eq!(
        call.data,
        schedule(MagicIntentBundleArgs {
            commit: Some(CommitTypeArgs::WithBaseActions {
                committed_accounts: vec![3],
                base_actions: vec![record_action(&a)],
            }),
            ..Default::default()
        }),
        "the bytes the official crate writes"
    );
    assert_eq!(call.committed(), [sponsor()]);
    assert!(call.undelegated().is_empty());
    assert_eq!(call.actions(), [world.record_ix(&a)]);
    assert_eq!(
        world.env.get::<Sponsor>(&sponsor()).commits,
        2,
        "one for Settle, one for Resend"
    );

    world.env.leave_rollup(&[sponsor()]);
    world.env.run_actions(call).expect("the scheduled action");
    let state = world.env.get::<Tally>(&tally(&a));
    assert_eq!((state.recorded, state.records), (9, 1));
}

#[test]
fn a_session_key_bumps_in_the_rollup() {
    let Some(mut world) = world(Dlp::Mock) else {
        return;
    };
    world.init(VALIDATOR).unwrap();
    let alice = world.user(11);
    let a = alice.pubkey();
    let key = world.env.funded(Keypair::new());
    let k = key.pubkey();
    // The session is opened on mainnet and never delegated; the rollup
    // reads it from there.
    world
        .open_session(&alice, &k, world.env.now + HOUR, ACTION_BUMP)
        .unwrap();
    assert_eq!(world.env.owner(&session(&a, &k)), Some(ID));
    world.env.enter_rollup(&[sponsor(), counter(&a)]);
    world.init_board().unwrap();
    world.post(10_000);
    world.bump(&key, &a, 2, Some(session(&a, &k))).unwrap();
    assert_eq!(world.count(&a), 2);
    assert_err(world.settle_as(&key, &a), KitError::InvalidAccount);
}

#[test]
fn a_wrong_commit_tail_is_refused() {
    let Some((mut world, alice)) = in_rollup(Dlp::Mock) else {
        return;
    };
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    let head = [
        rs(a),
        r(config()),
        w(counter(&a)),
        w(sponsor()),
        r(tally(&a)),
    ];
    let tail = commit_tail(&VALIDATOR);
    let send = |world: &mut World, tail: Vec<AccountMeta>| {
        let accounts = head.iter().cloned().chain(tail).collect();
        world
            .env
            .send(world.env.ix(vec![SETTLE], accounts), &[&alice])
    };

    assert_err(send(&mut world, vec![]), ProgramError::NotEnoughAccountKeys);
    assert_err(
        send(&mut world, tail[..2].to_vec()),
        ProgramError::NotEnoughAccountKeys,
    );
    let other_vault = commit_tail(&[8; 32])[1].clone();
    for (index, wrong) in [
        (0, w(MAGIC_VAULT)),   // not the magic context
        (0, r(MAGIC_CONTEXT)), // the context, but read-only
        (1, other_vault),      // another validator's fee vault
        (1, r(tail[1].pubkey)),
        (2, r(SYSTEM)), // not the Magic program
    ] {
        let mut bad = tail.clone();
        bad[index] = wrong;
        assert_err(send(&mut world, bad), KitError::MagicBlockInvalidAccount);
    }
    let state = world.env.get::<Counter>(&counter(&a));
    assert_eq!(state.settled, 0, "a refused settle changes nothing");
    assert_eq!(world.env.get::<Sponsor>(&sponsor()).commits, 0);
    send(&mut world, tail).expect("Settle with the right tail");
}
