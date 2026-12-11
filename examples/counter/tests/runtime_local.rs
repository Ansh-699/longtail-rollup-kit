#![cfg(feature = "runtime-tests")]
//! Every instruction against the built `counter.so` in local mode (no
//! validator): nothing is delegated or committed, and every check runs.

mod common;
use common::*;
use rollup_kit::{account::program_data_address, pinocchio::error::ProgramError};

/// A local world with a fresh reference value and one open counter.
fn setup() -> (World, Keypair) {
    let mut world = World::local();
    world.post(10_000);
    let alice = world.user(11);
    (world, alice)
}

fn outsider(world: &mut World) -> Keypair {
    world.env.funded(Keypair::new())
}

#[test]
fn init_writes_the_config_and_runs_once() {
    let mut world = World::new();
    world.init(LOCAL).unwrap();
    let state = world.env.get::<Config>(&config());
    assert_eq!(state.admin, world.admin().to_bytes());
    assert_eq!(state.reporter, world.reporter.pubkey().to_bytes());
    assert!(!state.rollup());
    assert_eq!(
        world.env.owner(&sponsor()),
        Some(ID),
        "nothing is delegated"
    );
    assert_err(world.init(LOCAL), KitError::AlreadyInitialized);
}

#[test]
fn init_refuses_a_wrong_address_and_short_data() {
    let mut world = World::new();
    let admin = world.admin();
    let mut data = vec![INIT];
    data.extend_from_slice(&[0; 64]);
    let program_data = world.env.program_data();
    let wrong = world.env.ix(
        data.clone(),
        vec![
            ws(admin),
            w(sponsor()),
            w(config()),
            r(SYSTEM),
            r(program_data),
        ],
    );
    assert_err(world.env.send_payer(wrong), KitError::InvalidAccount);
    let short = world.env.ix(data[..40].to_vec(), world.init_accounts());
    assert_err(world.env.send_payer(short), KitError::InvalidInstruction);
}

#[test]
fn only_the_upgrade_authority_inits() {
    let mut world = World::new();
    let mut data = vec![INIT];
    data.extend_from_slice(&[0; 64]);
    let send = |world: &mut World, accounts: Vec<AccountMeta>, signers: &[&Keypair]| {
        let ix = world.env.ix(data.clone(), accounts);
        world.env.send(ix, signers)
    };
    let admin = world.env.payer.insecure_clone();
    let good = world.init_accounts();

    // Not the program's ProgramData account: the program account itself
    // (the loader's, in the Program state), another program's ProgramData
    // (the right state, the wrong address), or no account of the loader.
    let other = Address::new_from_array([44; 32]);
    world.env.add_program(other, program_so!("counter"));
    for wrong in [ID, program_data_address(&other), config()] {
        let mut accounts = good.clone();
        accounts[4] = r(wrong);
        assert_err(
            send(&mut world, accounts, &[&admin]),
            KitError::InvalidAccount,
        );
    }
    // The right address, but not the loader's, or not in the ProgramData
    // state.
    let program_data = world.env.program_data();
    let loader = world.env.owner(&program_data).unwrap();
    world.env.set_owner(program_data, SYSTEM);
    assert_err(
        send(&mut world, good.clone(), &[&admin]),
        KitError::InvalidAccount,
    );
    world.env.set_owner(program_data, loader);
    let recorded = world.env.data(&program_data);
    let mut buffer = recorded.clone();
    buffer[0] = 1;
    world.env.set_data(program_data, buffer);
    assert_err(
        send(&mut world, good.clone(), &[&admin]),
        KitError::InvalidAccount,
    );
    world.env.set_data(program_data, recorded);

    // Someone else signing, the authority not signing, a program whose
    // upgrades are disabled.
    let squatter = world.env.funded(Keypair::new());
    let mut accounts = good.clone();
    accounts[0] = ws(squatter.pubkey());
    assert_err(
        send(&mut world, accounts, &[&squatter]),
        KitError::Unauthorized,
    );
    let mut accounts = good.clone();
    accounts[0] = w(admin.pubkey());
    assert_err(
        send(&mut world, accounts, &[&squatter]),
        ProgramError::MissingRequiredSignature,
    );
    // Upgrades disabled: the loader clears the option's tag and leaves the
    // old authority's address behind it, so the tag decides.
    world.env.set_upgrade_authority(None);
    assert_eq!(
        world.env.data(&program_data)[13..45],
        *admin.pubkey().as_ref()
    );
    assert_err(
        send(&mut world, good.clone(), &[&admin]),
        KitError::Unauthorized,
    );
    assert!(!world.env.exists(&config()), "nothing was created");

    // The upgrade authority, once set, inits.
    world.env.set_upgrade_authority(Some(admin.pubkey()));
    send(&mut world, good, &[&admin]).expect("Init by the upgrade authority");
    assert_eq!(
        world.env.get::<Config>(&config()).admin,
        admin.pubkey().to_bytes()
    );
}

#[test]
fn open_creates_the_counter_and_the_tally_once() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let state = world.env.get::<Counter>(&counter(&a));
    assert_eq!((state.owner, state.count), (a.to_bytes(), 0));
    assert_eq!(world.env.get::<Tally>(&tally(&a)).owner, a.to_bytes());
    assert_err(world.open(&alice), KitError::AlreadyInitialized);

    // Another wallet cannot open a counter at Alice's address.
    let bob = outsider(&mut world);
    let b = bob.pubkey();
    let accounts = vec![ws(b), r(config()), w(counter(&a)), w(tally(&b)), r(SYSTEM)];
    let stolen = world.env.ix(vec![OPEN], accounts);
    assert_err(world.env.send(stolen, &[&bob]), KitError::InvalidAccount);
}

#[test]
fn only_the_reporter_posts_and_the_caps_hold() {
    let (mut world, alice) = setup();
    let now = world.env.now;
    assert_err(
        world.post_as(&alice, 10_000, 0, now + 1),
        Error::Unauthorized,
    );

    let reporter = world.reporter.insecure_clone();
    world.env.set_time(now + 1);
    // 0.6% is the most one second allows.
    assert_err(
        world.post_as(&reporter, 10_061, 0, now + 1),
        KitError::MoveTooLarge,
    );
    assert_err(
        world.post_as(&reporter, 10_000, 101, now + 1),
        KitError::ConfidenceTooWide,
    );
    assert_err(
        world.post_as(&reporter, 10_000, 0, now),
        KitError::StalePost,
    );
    assert_err(
        world.post_as(&reporter, 10_000, 0, now + 4),
        KitError::StalePost,
    );
    assert_err(
        world.post_as(&reporter, 0, 0, now + 1),
        KitError::InvalidValue,
    );
    world.post_as(&reporter, 10_060, 100, now + 1).unwrap();
    let slot = world.env.get::<Board>(&board()).slot;
    assert_eq!(
        slot,
        Slot {
            value: 10_060,
            confidence: 100,
            publish_time: now + 1,
            sequence: 2
        }
    );
}

#[test]
fn the_owner_bumps_while_the_reference_is_fresh() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    world.bump(&alice, &a, 2, None).unwrap();
    let state = world.env.get::<Counter>(&counter(&a));
    assert_eq!((state.count, state.last_value), (7, 10_000));

    // Ten seconds after the publish time is still fresh, eleven is not.
    let published = world.env.get::<Board>(&board()).slot.publish_time;
    world.env.set_time(published + MAX_REFERENCE_AGE);
    world.bump(&alice, &a, 1, None).unwrap();
    world.env.set_time(published + MAX_REFERENCE_AGE + 1);
    assert_err(world.bump(&alice, &a, 1, None), Error::StaleReference);
    assert_eq!(world.count(&a), 8);

    world.post(10_010);
    assert_err(
        world.bump(&alice, &a, u64::MAX, None),
        KitError::ArithmeticOverflow,
    );
}

#[test]
fn a_bump_needs_a_reference_at_all() {
    let mut world = World::local();
    let alice = world.user(11);
    assert_err(
        world.bump(&alice, &alice.pubkey(), 1, None),
        Error::StaleReference,
    );
}

#[test]
fn nobody_else_bumps_a_counter() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let mallory = outsider(&mut world);
    assert_err(world.bump(&mallory, &a, 1, None), KitError::Unauthorized);
    // Naming some unrelated account as the session does not help.
    assert_err(
        world.bump(&mallory, &a, 1, Some(tally(&a))),
        KitError::Unauthorized,
    );
    assert_eq!(world.count(&a), 0);
}

#[test]
fn a_session_key_bumps_for_its_owner_until_it_expires() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let key = outsider(&mut world);
    let k = key.pubkey();
    let expires = world.env.now + HOUR;
    world
        .open_session(&alice, &k, expires, ACTION_BUMP)
        .unwrap();
    let state = world.env.get::<Session>(&session(&a, &k));
    assert_eq!(
        (state.owner, state.key, state.expires_at, state.actions),
        (a.to_bytes(), k.to_bytes(), expires, ACTION_BUMP)
    );
    world.bump(&key, &a, 3, Some(session(&a, &k))).unwrap();
    assert_eq!(world.count(&a), 3);
    // Without the session account the key is a stranger.
    assert_err(world.bump(&key, &a, 1, None), KitError::Unauthorized);

    world.env.set_time(expires - 1);
    world.post(10_000);
    assert_err(
        world.bump(&key, &a, 1, Some(session(&a, &k))),
        KitError::Unauthorized,
    );
    assert_eq!(world.count(&a), 3);
}

#[test]
fn a_session_works_only_for_its_owner_and_its_key() {
    let (mut world, alice) = setup();
    let bob = world.user(12);
    let (a, b) = (alice.pubkey(), bob.pubkey());
    let key = outsider(&mut world);
    let k = key.pubkey();
    let expires = world.env.now + HOUR;
    world
        .open_session(&alice, &k, expires, ACTION_BUMP)
        .unwrap();
    // Alice's session cannot bump Bob's counter.
    assert_err(
        world.bump(&key, &b, 1, Some(session(&a, &k))),
        KitError::Unauthorized,
    );
    // Nor can any other key use it.
    let other = outsider(&mut world);
    assert_err(
        world.bump(&other, &a, 1, Some(session(&a, &k))),
        KitError::Unauthorized,
    );
    assert_eq!((world.count(&a), world.count(&b)), (0, 0));
}

#[test]
fn a_session_key_cannot_settle_or_close() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let key = outsider(&mut world);
    let k = key.pubkey();
    let expires = world.env.now + HOUR;
    world
        .open_session(&alice, &k, expires, ACTION_BUMP)
        .unwrap();
    world.bump(&key, &a, 4, Some(session(&a, &k))).unwrap();
    // Settle derives the counter from the signer: a session key has none.
    assert_err(world.settle_as(&key, &a), KitError::InvalidAccount);
    let accounts = vec![ws(k), w(counter(&a)), w(tally(&a))];
    let close = world.env.ix(vec![CLOSE], accounts);
    assert_err(world.env.send(close, &[&key]), KitError::InvalidAccount);
    assert_eq!(world.env.get::<Counter>(&counter(&a)).settled, 0);
}

#[test]
fn session_opening_rules_and_closing_returns_the_rent() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let key = outsider(&mut world);
    let k = key.pubkey();
    let now = world.env.now;
    for (expires, actions) in [
        (now, ACTION_BUMP),                           // already over
        (now + MAX_SESSION_SECONDS + 1, ACTION_BUMP), // longer than one grant allows
        (now + HOUR, 0),                              // grants nothing
        (now + HOUR, 2),                              // a bit the program does not define
        (now + HOUR, ACTION_BUMP | 4),
    ] {
        assert_err(
            world.open_session(&alice, &k, expires, actions),
            KitError::InvalidInstruction,
        );
    }
    // A wallet cannot be its own session key, nor the zero key.
    assert_err(
        world.open_session(&alice, &a, now + HOUR, ACTION_BUMP),
        KitError::InvalidInstruction,
    );
    assert_err(
        world.open_session(&alice, &SYSTEM, now + HOUR, ACTION_BUMP),
        KitError::InvalidInstruction,
    );
    world
        .open_session(&alice, &k, now + MAX_SESSION_SECONDS, ACTION_BUMP)
        .unwrap();
    assert_err(
        world.open_session(&alice, &k, now + HOUR, ACTION_BUMP),
        KitError::AlreadyInitialized,
    );

    let rent = world.env.lamports(&session(&a, &k));
    let before = world.env.lamports(&a);
    world.close_session(&alice, &k).unwrap();
    assert!(!world.env.exists(&session(&a, &k)));
    // The fee payer is Alice, so the rent comes back less one signature.
    assert_eq!(world.env.lamports(&a), before + rent - 5_000);
    assert_err(
        world.bump(&key, &a, 1, Some(session(&a, &k))),
        KitError::Unauthorized,
    );
}

#[test]
fn only_the_owner_closes_a_session() {
    let (mut world, alice) = setup();
    let bob = world.user(12);
    let (a, b) = (alice.pubkey(), bob.pubkey());
    let k = outsider(&mut world).pubkey();
    world
        .open_session(&alice, &k, world.env.now + HOUR, ACTION_BUMP)
        .unwrap();
    let accounts = vec![ws(b), w(session(&a, &k))];
    let theft = world.env.ix(vec![CLOSE_SESSION], accounts);
    assert_err(world.env.send(theft, &[&bob]), KitError::InvalidAccount);
    assert!(world.env.exists(&session(&a, &k)));
}

#[test]
fn settle_then_record_is_idempotent_and_permissionless() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    // Nothing is settled yet, so there is nothing to record.
    world.record(&a).unwrap();
    assert_eq!(world.recorded(&a), 0);

    world.settle(&alice).unwrap();
    assert_eq!(world.env.get::<Counter>(&counter(&a)).settled, 5);
    assert_eq!(
        world.env.get::<Sponsor>(&sponsor()).commits,
        0,
        "local mode commits nothing"
    );
    world.record(&a).unwrap();
    world.record(&a).unwrap();
    let state = world.env.get::<Tally>(&tally(&a));
    assert_eq!((state.recorded, state.records), (5, 1));

    world.bump(&alice, &a, 2, None).unwrap();
    world.record(&a).unwrap();
    assert_eq!(world.recorded(&a), 5, "an unsettled bump is not recorded");
    world.settle(&alice).unwrap();
    world.record(&a).unwrap();
    let state = world.env.get::<Tally>(&tally(&a));
    assert_eq!((state.recorded, state.records), (7, 2));
}

#[test]
fn record_refuses_accounts_that_do_not_belong_together() {
    let (mut world, alice) = setup();
    let bob = world.user(12);
    let (a, b) = (alice.pubkey(), bob.pubkey());
    world.bump(&alice, &a, 5, None).unwrap();
    world.settle(&alice).unwrap();
    // Alice's counter cannot be recorded into Bob's tally.
    let crossed = world
        .env
        .ix(vec![RECORD], vec![r(counter(&a)), w(tally(&b))]);
    assert_err(world.env.send_payer(crossed), KitError::InvalidAccount);
    // A tally is not a counter.
    let swapped = world.env.ix(vec![RECORD], vec![r(tally(&a)), w(tally(&a))]);
    assert_err(world.env.send_payer(swapped), KitError::InvalidAccount);
    assert_eq!(world.recorded(&b), 0);
}

#[test]
fn only_the_owner_settles() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    let mallory = outsider(&mut world);
    assert_err(world.settle_as(&mallory, &a), KitError::InvalidAccount);
    assert_eq!(world.env.get::<Counter>(&counter(&a)).settled, 0);
}

#[test]
fn checkpoint_is_for_the_admin() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    assert_err(world.checkpoint_as(&alice, &a), Error::Unauthorized);
    let admin = world.env.payer.insecure_clone();
    world.checkpoint_as(&admin, &a).unwrap();
}

#[test]
fn release_and_close_need_everything_settled_and_recorded() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    assert_err(world.release(&alice), Error::NotSettled);
    assert_err(world.close(&alice), Error::NotSettled);
    world.settle(&alice).unwrap();
    world.release(&alice).unwrap();
    // Settled but not recorded on mainnet yet.
    assert_err(world.close(&alice), Error::NotSettled);
    world.record(&a).unwrap();

    let rent = world.env.lamports(&counter(&a)) + world.env.lamports(&tally(&a));
    let before = world.env.lamports(&a);
    world.close(&alice).unwrap();
    assert!(!world.env.exists(&counter(&a)) && !world.env.exists(&tally(&a)));
    assert_eq!(world.env.lamports(&a), before + rent - 5_000);
}

#[test]
fn exit_settles_in_one_step_and_only_for_the_owner() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    world.bump(&alice, &a, 5, None).unwrap();
    // Not somebody else, and not a session key: the counter is derived
    // from the signer.
    let mallory = outsider(&mut world);
    assert_err(world.exit_as(&mallory, &a), KitError::InvalidAccount);
    assert_eq!(world.env.get::<Counter>(&counter(&a)).settled, 0);

    world.exit(&alice).unwrap();
    assert_eq!(world.env.get::<Counter>(&counter(&a)).settled, 5);
    assert_eq!(
        world.env.get::<Sponsor>(&sponsor()).commits,
        0,
        "local mode commits nothing"
    );
    // Local mode schedules no action: Record is sent by hand, then Close.
    assert_err(world.close(&alice), Error::NotSettled);
    world.record(&a).unwrap();
    world.close(&alice).unwrap();
    assert!(!world.env.exists(&counter(&a)));
}

#[test]
fn resend_is_for_the_admin_and_a_real_counter() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    assert_err(world.resend_as(&alice, &a), Error::Unauthorized);
    let admin = world.env.payer.insecure_clone();
    // A tally where the counter belongs.
    let accounts = vec![
        rs(admin.pubkey()),
        r(config()),
        w(sponsor()),
        r(tally(&a)),
        r(tally(&a)),
    ];
    let swapped = world.env.ix(vec![RESEND], accounts);
    assert_err(world.env.send(swapped, &[&admin]), KitError::InvalidAccount);
    // In local mode it is only those checks.
    world.resend_as(&admin, &a).unwrap();
    assert_eq!(world.env.get::<Sponsor>(&sponsor()).commits, 0);
    assert_eq!(world.recorded(&a), 0);
}

#[test]
fn only_the_owner_closes_a_counter() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let mallory = outsider(&mut world);
    let m = mallory.pubkey();
    let accounts = vec![ws(m), w(counter(&a)), w(tally(&a))];
    let theft = world.env.ix(vec![CLOSE], accounts);
    assert_err(world.env.send(theft, &[&mallory]), KitError::InvalidAccount);
    assert!(world.env.exists(&counter(&a)));
}

#[test]
fn the_board_is_created_once_and_closed_by_the_admin() {
    let (mut world, alice) = setup();
    assert_eq!(world.board_nonce(), NONCE);
    // One board at a time, whatever the nonce.
    assert_err(world.init_board(), KitError::AlreadyInitialized);
    assert_err(world.init_board_at([5; 8]), KitError::AlreadyInitialized);
    assert_err(world.close_board_as(&alice), Error::Unauthorized);
    let admin = world.env.payer.insecure_clone();
    world.close_board_as(&admin).unwrap();
    assert!(!world.env.exists(&board()));
    assert_eq!(world.board_nonce(), [0; 8], "the sponsor forgets the nonce");
    // With no board there is no reference, so no bump.
    assert!(world.bump(&alice, &alice.pubkey(), 1, None).is_err());
    // All zeros would read as "no board": refused.
    assert_err(world.init_board_at([0; 8]), KitError::InvalidValue);
    world.init_board_at([5; 8]).unwrap();
    assert_eq!(world.board_nonce(), [5; 8]);
    assert_eq!(
        world.env.get::<Board>(&board_at(&[5; 8])).slot,
        Slot::default()
    );
}

#[test]
fn the_board_is_at_the_nonce_the_call_names() {
    let mut world = World::new();
    world.init(LOCAL).unwrap();
    // The board account must be the one the data's nonce gives.
    let accounts = vec![
        ws(world.admin()),
        r(config()),
        w(sponsor()),
        w(board_at(&[5; 8])),
        r(SYSTEM),
        w(MAGIC_VAULT),
        r(MAGIC_PROGRAM),
    ];
    let mut data = vec![INIT_BOARD];
    data.extend_from_slice(&NONCE);
    let wrong = world.env.ix(data, accounts);
    assert_err(world.env.send_payer(wrong), KitError::InvalidAccount);
    // A short nonce is malformed data.
    let accounts = vec![
        ws(world.admin()),
        r(config()),
        w(sponsor()),
        w(board()),
        r(SYSTEM),
        w(MAGIC_VAULT),
        r(MAGIC_PROGRAM),
    ];
    let short = world.env.ix(vec![INIT_BOARD, 9, 9, 9], accounts);
    assert_err(world.env.send_payer(short), KitError::InvalidInstruction);
    // On mainnet (local mode) an address someone funded is taken over, as
    // `create_pda` does for every mainnet account.
    world.env.squat(board());
    world.init_board().unwrap();
    assert_eq!(world.env.owner(&board()), Some(ID));
}

#[test]
fn readers_find_the_board_through_the_sponsor() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    world.post(10_000);
    // A board at any other address is refused, even one of this program.
    let admin = world.env.payer.insecure_clone();
    world.close_board_as(&admin).unwrap();
    world.init_board_at([5; 8]).unwrap();
    let mut data = vec![BUMP];
    data.extend_from_slice(&1u64.to_le_bytes());
    let elsewhere = world
        .env
        .ix(data, vec![rs(a), w(counter(&a)), r(sponsor()), r(config())]);
    assert_err(
        world.env.send(elsewhere, &[&alice]),
        KitError::InvalidAccount,
    );
    world.post(10_000);
    world.bump(&alice, &a, 1, None).unwrap();
    assert_eq!(world.count(&a), 1);
}

#[test]
fn unknown_and_empty_instructions_are_refused() {
    let (mut world, _alice) = setup();
    // 15 is the first opcode the program does not have.
    for data in [vec![], vec![15], vec![195], vec![255]] {
        let ix = world.env.ix(data, vec![r(config())]);
        assert_err(world.env.send_payer(ix), Error::InvalidInstruction);
    }
    // Too few accounts.
    let ix = world.env.ix(vec![RECORD], vec![r(config())]);
    assert_err(world.env.send_payer(ix), ProgramError::NotEnoughAccountKeys);
}

#[test]
fn nobody_but_the_delegation_program_can_call_the_undelegate_callback() {
    let (mut world, alice) = setup();
    let admin = world.admin();
    // The callback creates the account from the buffer's bytes, so a forged
    // call could write any state. Try it on Bob's counter, which does not
    // exist yet, and on Alice's, which does.
    let bob = Address::new_from_array([12; 32]);
    for owner in [bob, alice.pubkey()] {
        let target = counter(&owner);
        // Borsh seeds ["counter", owner].
        let mut data = rollup_kit::magicblock::EXTERNAL_UNDELEGATE_DISCRIMINATOR.to_vec();
        data.extend_from_slice(&2u32.to_le_bytes());
        for seed in [COUNTER_SEED, owner.as_ref()] {
            data.extend_from_slice(&(seed.len() as u32).to_le_bytes());
            data.extend_from_slice(seed);
        }
        let buffer = Address::find_program_address(
            &[b"undelegate-buffer", target.as_ref()],
            &DELEGATION_PROGRAM,
        )
        .0;
        // The right buffer address, but nobody can sign for it.
        let unsigned = world.env.ix(
            data.clone(),
            vec![w(target), r(buffer), ws(admin), r(SYSTEM)],
        );
        assert_err(
            world.env.send_payer(unsigned),
            KitError::MagicBlockInvalidAccount,
        );
        // A buffer the caller can sign for is not the delegation program's.
        let forged = world.env.ix(
            data.clone(),
            vec![w(target), rs(admin), ws(admin), r(SYSTEM)],
        );
        assert_err(
            world.env.send_payer(forged),
            KitError::MagicBlockInvalidAccount,
        );
        // No seeds at all.
        let bare = world.env.ix(
            data[..8].to_vec(),
            vec![w(target), r(buffer), ws(admin), r(SYSTEM)],
        );
        assert!(world.env.send_payer(bare).is_err());
    }
    assert!(!world.env.exists(&counter(&bob)), "nothing was created");
    assert_eq!(world.env.owner(&counter(&alice.pubkey())), Some(ID));
    assert_eq!(world.count(&alice.pubkey()), 0);
}

#[test]
fn an_owner_who_did_not_sign_authorises_nothing() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let key = outsider(&mut world).pubkey();
    world
        .open_session(&alice, &key, world.env.now + HOUR, ACTION_BUMP)
        .unwrap();
    world.bump(&alice, &a, 5, None).unwrap();
    // Mallory pays and names Alice where her signature belongs.
    let mallory = outsider(&mut world);
    let mut bump = vec![BUMP];
    bump.extend_from_slice(&1u64.to_le_bytes());
    let attempts = [
        (bump, vec![r(a), w(counter(&a)), r(sponsor()), r(board())]),
        (
            vec![SETTLE],
            vec![
                r(a),
                r(config()),
                w(counter(&a)),
                w(sponsor()),
                r(tally(&a)),
            ],
        ),
        (
            vec![RELEASE],
            vec![r(a), r(config()), w(counter(&a)), w(sponsor())],
        ),
        (vec![CLOSE], vec![w(a), w(counter(&a)), w(tally(&a))]),
        (vec![CLOSE_SESSION], vec![w(a), w(session(&a, &key))]),
        (
            vec![EXIT],
            vec![
                r(a),
                r(config()),
                w(counter(&a)),
                w(sponsor()),
                r(tally(&a)),
            ],
        ),
    ];
    for (data, accounts) in attempts {
        let ix = world.env.ix(data, accounts);
        assert_err(
            world.env.send(ix, &[&mallory]),
            ProgramError::MissingRequiredSignature,
        );
    }
    let state = world.env.get::<Counter>(&counter(&a));
    assert_eq!((state.count, state.settled), (5, 0));
    assert!(world.env.exists(&session(&a, &key)));
}

#[test]
fn a_session_must_grant_the_action_and_live_on_mainnet() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let key = outsider(&mut world);
    let k = key.pubkey();
    let address = session(&a, &k);
    world
        .open_session(&alice, &k, world.env.now + HOUR, ACTION_BUMP)
        .unwrap();
    // A session whose bits do not include the action (byte 10 holds them).
    let mut bytes = world.env.data(&address);
    assert_eq!(bytes[10], ACTION_BUMP);
    bytes[10] = 2;
    world.env.set_data(address, bytes.clone());
    assert_err(
        world.bump(&key, &a, 1, Some(address)),
        KitError::Unauthorized,
    );
    // More bits than needed are fine.
    bytes[10] = ACTION_BUMP | 2;
    world.env.set_data(address, bytes);
    world.bump(&key, &a, 1, Some(address)).unwrap();
    // A session account held by the delegation program is not accepted.
    world.env.set_owner(address, DELEGATION_PROGRAM);
    assert_err(
        world.bump(&key, &a, 1, Some(address)),
        KitError::Unauthorized,
    );
    assert_eq!(world.count(&a), 1);
}

#[test]
fn accounts_that_are_written_must_be_writable() {
    let (mut world, alice) = setup();
    let a = alice.pubkey();
    let mut data = vec![BUMP];
    data.extend_from_slice(&1u64.to_le_bytes());
    let bump = world
        .env
        .ix(data, vec![rs(a), r(counter(&a)), r(sponsor()), r(board())]);
    assert_err(world.env.send(bump, &[&alice]), KitError::InvalidAccount);
    let record = world
        .env
        .ix(vec![RECORD], vec![r(counter(&a)), r(tally(&a))]);
    assert_err(world.env.send_payer(record), KitError::InvalidAccount);
}
