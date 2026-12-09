#![cfg(feature = "runtime-tests")]
//! Fixtures for the TypeScript package (`ts/`): the kit's error codes,
//! layouts and PDAs, live account bytes, and instructions taken from a
//! LiteSVM run in which every one of them succeeded. `ts/test` must
//! reproduce them byte for byte.
//!
//! ```sh
//! GENERATE_FIXTURES=1 cargo test -p counter --features runtime-tests --test abi_fixtures
//! ```
//! rewrites `ts/fixtures/kit.json`; without the variable the test fails if
//! the committed file is stale. A product program does the same for its own
//! client.

mod common;
use common::*;
use core::mem::offset_of;
use rollup_kit::magicblock::{fee_vault_address, ACTION_ESCROW_INDEX, ESCROW_TAG};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn instruction_json(name: &str, ix: &Instruction) -> String {
    let accounts: Vec<String> = ix
        .accounts
        .iter()
        .map(|m| format!("[\"{}\", {}, {}]", m.pubkey, m.is_signer, m.is_writable))
        .collect();
    format!(
        "    {{\"name\": \"{name}\", \"data\": \"{}\", \"accounts\": [{}]}}",
        hex(&ix.data),
        accounts.join(", ")
    )
}

/// Every kit error. The match has no wildcard, so a new variant does not
/// compile until it is added here and to the list below.
fn error_name(error: KitError) -> &'static str {
    match error {
        KitError::InvalidInstruction => "InvalidInstruction",
        KitError::InvalidAccount => "InvalidAccount",
        KitError::AlreadyInitialized => "AlreadyInitialized",
        KitError::ArithmeticOverflow => "ArithmeticOverflow",
        KitError::Unauthorized => "Unauthorized",
        KitError::MagicBlockInvalidAccount => "MagicBlockInvalidAccount",
        KitError::InvalidValue => "InvalidValue",
        KitError::ConfidenceTooWide => "ConfidenceTooWide",
        KitError::StalePost => "StalePost",
        KitError::MoveTooLarge => "MoveTooLarge",
    }
}

const ERRORS: [KitError; 10] = [
    KitError::InvalidInstruction,
    KitError::InvalidAccount,
    KitError::AlreadyInitialized,
    KitError::ArithmeticOverflow,
    KitError::Unauthorized,
    KitError::MagicBlockInvalidAccount,
    KitError::InvalidValue,
    KitError::ConfidenceTooWide,
    KitError::StalePost,
    KitError::MoveTooLarge,
];

fn build() -> String {
    let mut world = World::new();
    world.env.load_mock_delegation_program();
    world.env.load_mock_magic_program();
    world.init(VALIDATOR).unwrap();
    let alice = world.user(11);
    let a = alice.pubkey();
    let open = world.env.sent.last().unwrap().clone();

    let key = Address::new_from_array([21; 32]);
    let expires = world.env.now + HOUR;
    world
        .open_session(&alice, &key, expires, ACTION_BUMP)
        .unwrap();
    let open_session = world.env.sent.last().unwrap().clone();
    let session_bytes = world.env.data(&session(&a, &key));

    world.env.enter_rollup(&[sponsor(), counter(&a)]);
    world.init_board().unwrap();
    world.post(10_000);
    let board_bytes = world.env.data(&board());
    let slot = world.env.get::<Board>(&board()).slot;
    world.bump(&alice, &a, 5, None).unwrap();
    world.settle(&alice).unwrap();
    let settle = world.env.sent.last().unwrap().clone();

    world.close_session(&alice, &key).unwrap();
    let close_session = world.env.sent.last().unwrap().clone();

    let mint = Address::new_from_array([2; 32]);
    let validator = Address::new_from_array(VALIDATOR);
    let dlp = |tag: &[u8], account: &Address| {
        Address::find_program_address(&[tag, account.as_ref()], &DELEGATION_PROGRAM).0
    };
    let pdas = [
        ("config", config()),
        ("sponsor", sponsor()),
        ("counter", counter(&a)),
        ("tally", tally(&a)),
        ("session", session(&a, &key)),
        ("delegationBuffer", pda(&[b"buffer", counter(&a).as_ref()])),
        ("delegationRecord", dlp(b"delegation", &counter(&a))),
        (
            "delegationMetadata",
            dlp(b"delegation-metadata", &counter(&a)),
        ),
        ("feeVault", fee_vault_address(&VALIDATOR)),
        (
            "actionEscrow",
            Address::find_program_address(
                &[ESCROW_TAG, sponsor().as_ref(), &[ACTION_ESCROW_INDEX]],
                &DELEGATION_PROGRAM,
            )
            .0,
        ),
        ("ata", world.env.ata(&a, &mint)),
        ("delegationProgram", DELEGATION_PROGRAM),
        ("magicProgram", MAGIC_PROGRAM),
        ("magicContext", MAGIC_CONTEXT),
        ("magicVault", MAGIC_VAULT),
        ("systemProgram", SYSTEM),
        ("tokenProgram", TOKEN_PROGRAM),
        ("ataProgram", ATA_PROGRAM),
    ];
    let pdas: Vec<String> = pdas
        .iter()
        .map(|(name, address)| format!("    \"{name}\": \"{address}\""))
        .collect();
    let errors: Vec<String> = ERRORS
        .iter()
        .map(|e| format!("    \"{}\": {}", error_name(*e), *e as u32))
        .collect();
    let instructions = [
        instruction_json("open", &open),
        instruction_json("openSession", &open_session),
        instruction_json("settle", &settle),
        instruction_json("closeSession", &close_session),
    ];

    format!(
        concat!(
            "{{\n",
            "  \"programId\": \"{program}\",\n",
            "  \"errors\": {{\n{errors}\n  }},\n",
            "  \"layouts\": {{\n",
            "    \"Session\": {{\"size\": {session_size}, \"fields\": {{\"actions\": {s_actions}, \"owner\": {s_owner}, \"key\": {s_key}, \"expires_at\": {s_expires}}}}},\n",
            "    \"Slot\": {{\"size\": {slot_size}, \"fields\": {{\"value\": {v}, \"confidence\": {c}, \"publish_time\": {p}, \"sequence\": {q}}}}}\n",
            "  }},\n",
            "  \"inputs\": {{\"owner\": \"{owner}\", \"sessionKey\": \"{key}\", \"validator\": \"{validator}\", \"mint\": \"{mint}\", \"expiresAt\": \"{expires}\", \"actions\": {actions}, \"openSessionOpcode\": {open_op}, \"closeSessionOpcode\": {close_op}, \"openOpcode\": {open_opcode}, \"settleOpcode\": {settle_opcode}}},\n",
            "  \"pdas\": {{\n{pdas}\n  }},\n",
            "  \"samples\": {{\n",
            "    \"session\": {{\"hex\": \"{session_hex}\", \"values\": {{\"owner\": \"{owner}\", \"key\": \"{key}\", \"expiresAt\": \"{expires}\", \"actions\": {actions}}}}},\n",
            "    \"board\": {{\"hex\": \"{board_hex}\", \"slotOffset\": {slot_offset}, \"values\": {{\"value\": \"{slot_value}\", \"confidence\": \"{slot_confidence}\", \"publishTime\": \"{slot_publish}\", \"sequence\": \"{slot_sequence}\"}}}}\n",
            "  }},\n",
            "  \"instructions\": [\n{instructions}\n  ]\n",
            "}}\n"
        ),
        program = ID,
        errors = errors.join(",\n"),
        session_size = size_of::<Session>(),
        s_actions = offset_of!(Session, actions),
        s_owner = offset_of!(Session, owner),
        s_key = offset_of!(Session, key),
        s_expires = offset_of!(Session, expires_at),
        slot_size = size_of::<Slot>(),
        v = offset_of!(Slot, value),
        c = offset_of!(Slot, confidence),
        p = offset_of!(Slot, publish_time),
        q = offset_of!(Slot, sequence),
        owner = a,
        key = key,
        validator = validator,
        mint = mint,
        expires = expires,
        actions = ACTION_BUMP,
        open_op = OPEN_SESSION,
        close_op = CLOSE_SESSION,
        open_opcode = OPEN,
        settle_opcode = SETTLE,
        pdas = pdas.join(",\n"),
        session_hex = hex(&session_bytes),
        board_hex = hex(&board_bytes),
        slot_offset = offset_of!(Board, slot),
        slot_value = slot.value,
        slot_confidence = slot.confidence,
        slot_publish = slot.publish_time,
        slot_sequence = slot.sequence,
        instructions = instructions.join(",\n"),
    )
}

#[test]
fn client_fixtures_are_current() {
    let json = build();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ts/fixtures/kit.json");
    if std::env::var("GENERATE_FIXTURES").is_ok() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, json).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).expect("run with GENERATE_FIXTURES=1 first");
    assert!(
        committed == json,
        "ts/fixtures/kit.json is stale: rerun with GENERATE_FIXTURES=1"
    );
}
