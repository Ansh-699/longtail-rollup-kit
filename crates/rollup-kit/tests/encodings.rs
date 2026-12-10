//! The hand-rolled MagicBlock encodings in `src/magicblock.rs`, byte for
//! byte against the official crates' own serialisation.

use dlp_api as dlp;
use magic::args::{
    ActionArgs, BaseActionArgs, CommitTypeArgs, MagicIntentBundleArgs, ShortAccountMeta,
};
use magic::instruction::MagicBlockInstruction;
use magicblock_magic_program_api as magic;
use rollup_kit::magicblock::*;
use solana_address::Address;

const USER_SEED: &[u8] = b"user";
const MARKET_SEED: &[u8] = b"market";

fn pk(address: &Address) -> magic::Pubkey {
    magic::Pubkey::new_from_array(address.to_bytes())
}

fn borsh_seeds(seeds: Vec<Vec<u8>>) -> Vec<u8> {
    use dlp::compat::borsh::BorshSerialize;
    let mut out = vec![];
    seeds.serialize(&mut out).unwrap();
    out
}

#[test]
fn program_ids_match_the_official_crates() {
    assert_eq!(MAGIC_PROGRAM_ID.to_bytes(), magic::id().to_bytes());
    assert_eq!(
        MAGIC_CONTEXT_ID.to_bytes(),
        magic::MAGIC_CONTEXT_PUBKEY.to_bytes()
    );
    assert_eq!(
        EPHEMERAL_VAULT_ID.to_bytes(),
        magic::EPHEMERAL_VAULT_PUBKEY.to_bytes()
    );
    assert_eq!(DELEGATION_PROGRAM_ID.to_bytes(), dlp::id().to_bytes());
}

#[test]
fn fee_vault_and_escrow_pdas_match() {
    let validator = [9u8; 32];
    let ours = fee_vault_address(&validator);
    let theirs = dlp::pda::magic_fee_vault_pda_from_validator(
        &dlp::compat::Pubkey::new_from_array(validator),
    );
    assert_eq!(ours.to_bytes(), theirs.to_bytes());

    let authority = Address::new_from_array([4; 32]);
    let (ours, _) = Address::find_program_address(
        &[ESCROW_TAG, authority.as_ref(), &[ACTION_ESCROW_INDEX]],
        &DELEGATION_PROGRAM_ID,
    );
    let theirs = dlp::pda::ephemeral_balance_pda_from_payer(
        &dlp::compat::Pubkey::new_from_array(authority.to_bytes()),
        ACTION_ESCROW_INDEX,
    );
    assert_eq!(ours.to_bytes(), theirs.to_bytes());
}

#[test]
fn delegation_pda_tags_match() {
    let account = dlp::compat::Pubkey::new_from_array([6; 32]);
    let ours = |tag: &[u8]| {
        Address::find_program_address(&[tag, account.as_ref()], &DELEGATION_PROGRAM_ID)
            .0
            .to_bytes()
    };
    assert_eq!(
        ours(DELEGATION_RECORD_TAG),
        dlp::pda::delegation_record_pda_from_delegated_account(&account).to_bytes()
    );
    assert_eq!(
        ours(DELEGATION_METADATA_TAG),
        dlp::pda::delegation_metadata_pda_from_delegated_account(&account).to_bytes()
    );
    let owner_program = dlp::compat::Pubkey::new_from_array([8; 32]);
    let buffer = Address::find_program_address(
        &[DELEGATE_BUFFER_TAG, account.as_ref()],
        &Address::new_from_array(owner_program.to_bytes()),
    )
    .0;
    assert_eq!(
        buffer.to_bytes(),
        dlp::pda::delegate_buffer_pda_from_delegated_account_and_owner_program(
            &account,
            &owner_program
        )
        .to_bytes()
    );
}

#[test]
fn delegate_data_matches_borsh_delegate_args() {
    use dlp::compat::borsh::BorshSerialize;
    let validator = Address::new_from_array([9; 32]);
    let (a, b) = ([7u8; 32], [5u8; 32]);
    for seeds in [
        vec![USER_SEED, &a[..]],
        vec![MARKET_SEED, &3u16.to_le_bytes()[..]],
        // The largest payload the kit accepts: four 32-byte seeds.
        vec![&a[..], &b[..], &a[..], &b[..]],
        vec![b"seat", &a[..], &b[..], &7u64.to_le_bytes()[..]],
    ] {
        let mut out = [0u8; DELEGATE_DATA_MAX];
        let len = encode_delegate_data(&seeds, &validator, &mut out).unwrap();
        let mut expected = 0u64.to_le_bytes().to_vec();
        dlp::args::DelegateArgs {
            commit_frequency_ms: COMMIT_FREQUENCY_MS,
            seeds: seeds.iter().map(|s| s.to_vec()).collect(),
            validator: Some(dlp::compat::Pubkey::new_from_array(validator.to_bytes())),
        }
        .serialize(&mut expected)
        .unwrap();
        assert_eq!(&out[..len], expected.as_slice());
    }
}

#[test]
fn seeds_that_could_not_come_back_are_not_delegated() {
    let validator = Address::new_from_array([9; 32]);
    let mut out = [0u8; DELEGATE_DATA_MAX];
    let long = [1u8; 33];
    let one = [1u8];
    for bad in [
        vec![],
        vec![&long[..]],
        vec![&one[..], &one[..], &one[..], &one[..], &one[..]],
    ] {
        assert!(encode_delegate_data(&bad, &validator, &mut out).is_err());
        // The undelegate callback would refuse the same seeds.
        let payload = borsh_seeds(bad.iter().map(|s| s.to_vec()).collect());
        let mut scratch: [&[u8]; MAX_SEEDS] = [&[]; MAX_SEEDS];
        assert!(parse_seeds(&payload, &mut scratch).is_err());
    }
}

#[test]
fn commit_data_matches_bincode_intent_bundle() {
    for index in [0u8, 3] {
        let expected = bincode::serialize(&MagicBlockInstruction::ScheduleIntentBundle(
            MagicIntentBundleArgs {
                commit: Some(CommitTypeArgs::Standalone(vec![index])),
                ..Default::default()
            },
        ))
        .unwrap();
        assert_eq!(encode_commit(index).as_slice(), expected.as_slice());
    }
}

#[test]
fn one_intent_for_two_accounts_matches_bincode() {
    for indices in [vec![3u8], vec![3, 4], vec![3, 0]] {
        let expected = bincode::serialize(&MagicBlockInstruction::ScheduleIntentBundle(
            MagicIntentBundleArgs {
                commit: Some(CommitTypeArgs::Standalone(indices.clone())),
                ..Default::default()
            },
        ))
        .unwrap();
        let (data, len) = encode_commit_indices(&indices).unwrap();
        assert_eq!(&data[..len], expected.as_slice());
    }
    assert_eq!(
        encode_commit_indices(&[3]).unwrap().0[..COMMIT_DATA_LEN],
        encode_commit(3)
    );
    assert!(encode_commit_indices(&[]).is_err());
    assert!(encode_commit_indices(&[3, 4, 5]).is_err());
}

fn action_bundle(destination: &Address, data: &[u8], accounts: &[(&Address, bool)]) -> Vec<u8> {
    bincode::serialize(&MagicBlockInstruction::ScheduleIntentBundle(
        MagicIntentBundleArgs {
            commit: Some(CommitTypeArgs::WithBaseActions {
                committed_accounts: vec![3],
                base_actions: vec![BaseActionArgs {
                    args: ActionArgs {
                        escrow_index: ACTION_ESCROW_INDEX,
                        data: data.to_vec(),
                    },
                    compute_units: ACTION_COMPUTE_UNITS,
                    escrow_authority: 0,
                    destination_program: pk(destination),
                    accounts: accounts
                        .iter()
                        .map(|(address, writable)| ShortAccountMeta {
                            pubkey: pk(address),
                            is_writable: *writable,
                        })
                        .collect(),
                }],
            }),
            ..Default::default()
        },
    ))
    .unwrap()
}

#[test]
fn commit_with_action_matches_bincode_intent_bundle() {
    let destination = Address::new_from_array([1; 32]);
    let a = Address::new_from_array([2; 32]);
    let b = Address::new_from_array([3; 32]);
    let data = [18u8];
    let accounts = [(&a, false), (&b, true)];
    let mut out = [0u8; ACTION_COMMIT_DATA_MAX];
    let len = encode_commit_with_action(&destination, &data, &accounts, &mut out).unwrap();
    assert_eq!(&out[..len], action_bundle(&destination, &data, &accounts));
}

#[test]
fn commit_with_action_at_its_limits() {
    let destination = Address::new_from_array([1; 32]);
    let keys: Vec<Address> = (0..=MAX_ACTION_ACCOUNTS as u8)
        .map(|i| Address::new_from_array([i + 10; 32]))
        .collect();
    let metas: Vec<(&Address, bool)> = keys.iter().map(|k| (k, k.to_bytes()[0] % 2 == 0)).collect();
    let data: Vec<u8> = (0..=MAX_ACTION_DATA as u8).collect();
    let mut out = [0u8; ACTION_COMMIT_DATA_MAX];

    // 64 bytes of data and 12 accounts fill the buffer exactly.
    let (full_data, full_metas) = (&data[..MAX_ACTION_DATA], &metas[..MAX_ACTION_ACCOUNTS]);
    let len = encode_commit_with_action(&destination, full_data, full_metas, &mut out).unwrap();
    assert_eq!(len, ACTION_COMMIT_DATA_MAX);
    assert_eq!(
        &out[..len],
        action_bundle(&destination, full_data, full_metas)
    );

    // No data and no accounts is still a valid action.
    let len = encode_commit_with_action(&destination, &[], &[], &mut out).unwrap();
    assert_eq!(&out[..len], action_bundle(&destination, &[], &[]));

    // One byte or one account more is refused, not truncated.
    assert!(encode_commit_with_action(&destination, &data, full_metas, &mut out).is_err());
    assert!(encode_commit_with_action(&destination, full_data, &metas, &mut out).is_err());
}

#[test]
fn create_ephemeral_matches_bincode() {
    let expected =
        bincode::serialize(&MagicBlockInstruction::CreateEphemeralAccount { data_len: 10_184 })
            .unwrap();
    assert_eq!(
        encode_create_ephemeral(10_184).as_slice(),
        expected.as_slice()
    );
}

#[test]
fn commit_and_undelegate_matches_bincode_intent_bundle() {
    use magic::args::{CommitAndUndelegateArgs, UndelegateTypeArgs};
    for (count, indices) in [(1u8, vec![3u8]), (2, vec![3, 4])] {
        let expected = bincode::serialize(&MagicBlockInstruction::ScheduleIntentBundle(
            MagicIntentBundleArgs {
                commit_and_undelegate: Some(CommitAndUndelegateArgs {
                    commit_type: CommitTypeArgs::Standalone(indices),
                    undelegate_type: UndelegateTypeArgs::Standalone,
                }),
                ..Default::default()
            },
        ))
        .unwrap();
        let (data, len) = encode_commit_and_undelegate(count).unwrap();
        assert_eq!(&data[..len], expected.as_slice());
    }
    assert!(encode_commit_and_undelegate(0).is_err() && encode_commit_and_undelegate(3).is_err());
}

/// What the official crate writes for a commit of account 3 that hands it
/// back and then runs one action on mainnet.
fn undelegate_action_bundle(
    destination: &Address,
    data: &[u8],
    accounts: &[(&Address, bool)],
) -> Vec<u8> {
    use magic::args::{CommitAndUndelegateArgs, UndelegateTypeArgs};
    bincode::serialize(&MagicBlockInstruction::ScheduleIntentBundle(
        MagicIntentBundleArgs {
            commit_and_undelegate: Some(CommitAndUndelegateArgs {
                commit_type: CommitTypeArgs::Standalone(vec![3]),
                undelegate_type: UndelegateTypeArgs::WithBaseActions {
                    base_actions: vec![BaseActionArgs {
                        args: ActionArgs {
                            escrow_index: ACTION_ESCROW_INDEX,
                            data: data.to_vec(),
                        },
                        compute_units: ACTION_COMPUTE_UNITS,
                        escrow_authority: 0,
                        destination_program: pk(destination),
                        accounts: accounts
                            .iter()
                            .map(|(address, writable)| ShortAccountMeta {
                                pubkey: pk(address),
                                is_writable: *writable,
                            })
                            .collect(),
                    }],
                },
            }),
            ..Default::default()
        },
    ))
    .unwrap()
}

#[test]
fn commit_and_undelegate_with_action_matches_bincode_intent_bundle() {
    let destination = Address::new_from_array([1; 32]);
    let keys: Vec<Address> = (0..=MAX_ACTION_ACCOUNTS as u8)
        .map(|i| Address::new_from_array([i + 10; 32]))
        .collect();
    let metas: Vec<(&Address, bool)> = keys.iter().map(|k| (k, k.to_bytes()[0] % 2 == 0)).collect();
    let data: Vec<u8> = (0..=MAX_ACTION_DATA as u8).collect();
    // Stale bytes in the buffer must not leak into the encoding.
    let mut out = [0xAAu8; UNDELEGATE_ACTION_DATA_MAX];
    let mut check = |data: &[u8], metas: &[(&Address, bool)]| {
        let len =
            encode_commit_and_undelegate_with_action(&destination, data, metas, &mut out).unwrap();
        assert_eq!(
            &out[..len],
            undelegate_action_bundle(&destination, data, metas)
        );
        len
    };
    // One opcode byte over a few accounts, nothing at all, and the most the
    // kit allows, which fills the buffer exactly.
    check(&[14], &metas[..3]);
    check(&[], &[]);
    let (full_data, full_metas) = (&data[..MAX_ACTION_DATA], &metas[..MAX_ACTION_ACCOUNTS]);
    assert_eq!(check(full_data, full_metas), UNDELEGATE_ACTION_DATA_MAX);

    // One byte or one account more is refused, not truncated.
    for (data, metas) in [(&data[..], full_metas), (full_data, &metas[..])] {
        assert!(
            encode_commit_and_undelegate_with_action(&destination, data, metas, &mut out).is_err()
        );
    }
}

#[test]
fn the_undelegation_carries_the_action_not_the_commit() {
    use magic::args::UndelegateTypeArgs;
    let destination = Address::new_from_array([7; 32]);
    let (a, b) = (
        Address::new_from_array([2; 32]),
        Address::new_from_array([3; 32]),
    );
    let mut out = [0u8; UNDELEGATE_ACTION_DATA_MAX];
    let len = encode_commit_and_undelegate_with_action(
        &destination,
        &[14, 1, 2],
        &[(&a, true), (&b, false)],
        &mut out,
    )
    .unwrap();
    let MagicBlockInstruction::ScheduleIntentBundle(bundle) =
        bincode::deserialize(&out[..len]).unwrap()
    else {
        panic!("not a ScheduleIntentBundle");
    };
    assert!(bundle.commit.is_none() && bundle.commit_finalize.is_none());
    assert!(
        bundle.commit_finalize_and_undelegate.is_none() && bundle.standalone_actions.is_empty()
    );
    let both = bundle.commit_and_undelegate.expect("commit and undelegate");
    // Committed with nothing attached: the action runs once the account is
    // back with its program.
    assert_eq!(both.commit_type, CommitTypeArgs::Standalone(vec![3]));
    let UndelegateTypeArgs::WithBaseActions { base_actions } = both.undelegate_type else {
        panic!("the undelegation carries no action");
    };
    assert_eq!(base_actions.len(), 1);
    assert_eq!(base_actions[0].args.data, [14, 1, 2]);
    assert_eq!(base_actions[0].destination_program, pk(&destination));
    assert_eq!(
        base_actions[0].accounts,
        [
            ShortAccountMeta {
                pubkey: pk(&a),
                is_writable: true
            },
            ShortAccountMeta {
                pubkey: pk(&b),
                is_writable: false
            }
        ]
    );
}

#[test]
fn close_ephemeral_matches_bincode() {
    let expected = bincode::serialize(&MagicBlockInstruction::CloseEphemeralAccount).unwrap();
    assert_eq!(encode_close_ephemeral().as_slice(), expected.as_slice());
}

#[test]
fn undelegate_callback_constants_match_the_delegation_program() {
    assert_eq!(
        EXTERNAL_UNDELEGATE_DISCRIMINATOR,
        dlp::consts::EXTERNAL_UNDELEGATE_DISCRIMINATOR
    );
    assert_eq!(UNDELEGATE_BUFFER_TAG, dlp::pda::UNDELEGATE_BUFFER_TAG);
}

#[test]
fn seeds_parse_from_borsh_and_reject_anything_else() {
    let owner = [7u8; 32];
    let payload = borsh_seeds(vec![USER_SEED.to_vec(), owner.to_vec()]);
    let mut out: [&[u8]; MAX_SEEDS] = [&[]; MAX_SEEDS];
    assert_eq!(parse_seeds(&payload, &mut out).unwrap(), 2);
    assert_eq!((out[0], out[1]), (USER_SEED, &owner[..]));
    // Trailing bytes, no seeds, too many, too long, or truncated.
    let mut trailing = payload.clone();
    trailing.push(0);
    for bad in [
        trailing,
        borsh_seeds(vec![]),
        borsh_seeds(vec![vec![1u8]; 5]),
        borsh_seeds(vec![vec![1u8; 33]]),
        payload[..payload.len() - 1].to_vec(),
    ] {
        let mut scratch: [&[u8]; MAX_SEEDS] = [&[]; MAX_SEEDS];
        assert!(parse_seeds(&bad, &mut scratch).is_err());
    }
}

#[test]
fn whatever_delegates_parses_back_to_the_same_seeds() {
    let (a, b) = ([7u8; 32], [5u8; 32]);
    let seeds: [&[u8]; 4] = [b"seat", &a, &b, &[9]];
    let mut payload = [0u8; MAX_SEEDS_PAYLOAD];
    let len = encode_seeds(&seeds, &mut payload).unwrap();
    let mut out: [&[u8]; MAX_SEEDS] = [&[]; MAX_SEEDS];
    assert_eq!(parse_seeds(&payload[..len], &mut out).unwrap(), 4);
    assert_eq!(out, seeds);
}
