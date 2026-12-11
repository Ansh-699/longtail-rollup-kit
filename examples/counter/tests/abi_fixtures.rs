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
use rollup_kit_test::spl_token_interface::instruction as token_ix;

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
        KitError::AddressTaken => "AddressTaken",
    }
}

const ERRORS: [KitError; 11] = [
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
    KitError::AddressTaken,
];

/// Instructions of other programs that the client encodes, and the inputs
/// they were built from.
struct Other {
    inputs: String,
    instructions: Vec<(&'static str, Instruction)>,
}

/// Creates two mints, an associated token account and a balance through
/// the real System, SPL Token, associated token and compute budget
/// programs. Every instruction returned here was executed.
fn other_programs(world: &mut World, owner: &Address) -> Other {
    const DECIMALS: u8 = 9;
    const AMOUNT: u64 = 1_500_000_000;
    const UNITS: u32 = 300_000;
    const PRICE: u64 = 1_000;
    let compute_budget: Address = "ComputeBudget111111111111111111111111111111"
        .parse()
        .unwrap();
    let admin = world.env.payer.insecure_clone();
    let payer = admin.pubkey();
    let rent = world.env.svm.minimum_balance_for_rent_exemption(82);
    // SystemInstruction::CreateAccount { lamports, space, owner }.
    let create_account = |mint: &Address| {
        let mut data = 0u32.to_le_bytes().to_vec();
        data.extend_from_slice(&rent.to_le_bytes());
        data.extend_from_slice(&82u64.to_le_bytes());
        data.extend_from_slice(TOKEN_PROGRAM.as_ref());
        Instruction {
            program_id: SYSTEM,
            accounts: vec![ws(payer), ws(*mint)],
            data,
        }
    };

    let mint_key = Keypair::new_from_array([31; 32]);
    let mint = mint_key.pubkey();
    let create_mint = create_account(&mint);
    let init_mint =
        token_ix::initialize_mint2(&TOKEN_PROGRAM, &mint, &payer, None, DECIMALS).unwrap();
    world
        .env
        .send_all(
            &[create_mint.clone(), init_mint.clone()],
            &[&admin, &mint_key],
        )
        .expect("create a mint");

    // A second mint whose accounts `freezer` can freeze.
    let frozen_key = Keypair::new_from_array([32; 32]);
    let frozen = frozen_key.pubkey();
    let freezer = Address::new_from_array([33; 32]);
    let init_frozen =
        token_ix::initialize_mint2(&TOKEN_PROGRAM, &frozen, &payer, Some(&freezer), DECIMALS)
            .unwrap();
    world
        .env
        .send_all(
            &[create_account(&frozen), init_frozen.clone()],
            &[&admin, &frozen_key],
        )
        .expect("create a mint with a freeze authority");

    // AssociatedTokenAccountInstruction::CreateIdempotent.
    let ata = world.env.ata(owner, &mint);
    let create_ata = Instruction {
        program_id: ATA_PROGRAM,
        accounts: vec![
            ws(payer),
            w(ata),
            r(*owner),
            r(mint),
            r(SYSTEM),
            r(TOKEN_PROGRAM),
        ],
        data: vec![1],
    };
    let mint_to = token_ix::mint_to(&TOKEN_PROGRAM, &mint, &ata, &payer, &[], AMOUNT).unwrap();
    let budget = |tag: u8, value: &[u8]| Instruction {
        program_id: compute_budget,
        accounts: vec![],
        data: [&[tag][..], value].concat(),
    };
    let limit = budget(2, &UNITS.to_le_bytes());
    let price = budget(3, &PRICE.to_le_bytes());
    let before = world.env.lamports(&payer);
    world
        .env
        .send_all(
            &[
                limit.clone(),
                price.clone(),
                create_ata.clone(),
                mint_to.clone(),
            ],
            &[&admin],
        )
        .expect("open a token account and mint into it");
    assert_eq!(world.env.token_balance(&ata), AMOUNT);
    // The price was charged on the limit: 300,000 units at 1,000
    // micro-lamports each is 300 lamports on top of the signature fee and
    // the token account's rent.
    let token_account_rent = world.env.svm.minimum_balance_for_rent_exemption(165);
    assert_eq!(
        before - world.env.lamports(&payer),
        5_000 + 300 + token_account_rent
    );
    // Creating the account again does nothing, and a limit too low for the
    // work fails the transaction: both instructions mean what they say.
    world
        .env
        .send_all(std::slice::from_ref(&create_ata), &[&admin])
        .expect("idempotent");
    let starved = world
        .env
        .send_all(
            &[budget(2, &200u32.to_le_bytes()), mint_to.clone()],
            &[&admin],
        )
        .expect_err("200 compute units cannot mint");
    assert!(starved.contains("exceeded"), "{starved}");
    assert_eq!(world.env.token_balance(&ata), AMOUNT);

    Other {
        inputs: format!(
            "{{\"payer\": \"{payer}\", \"mint\": \"{mint}\", \"frozenMint\": \"{frozen}\", \"freezeAuthority\": \"{freezer}\", \"owner\": \"{owner}\", \"ata\": \"{ata}\", \"decimals\": {DECIMALS}, \"mintRent\": \"{rent}\", \"amount\": \"{AMOUNT}\", \"computeUnits\": {UNITS}, \"computePrice\": \"{PRICE}\"}}"
        ),
        instructions: vec![
            ("createMintAccount", create_mint),
            ("initializeMint", init_mint),
            ("initializeMintWithFreeze", init_frozen),
            ("createAta", create_ata),
            ("mintTo", mint_to),
            ("computeUnitLimit", limit),
            ("computeUnitPrice", price),
        ],
    }
}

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

    let other = other_programs(&mut world, &a);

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
        ("programData", world.env.program_data()),
        ("board", board()),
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
    let mut instructions = vec![
        instruction_json("open", &open),
        instruction_json("openSession", &open_session),
        instruction_json("settle", &settle),
        instruction_json("closeSession", &close_session),
    ];
    instructions.extend(
        other
            .instructions
            .iter()
            .map(|(name, ix)| instruction_json(name, ix)),
    );

    format!(
        concat!(
            "{{\n",
            "  \"programId\": \"{program}\",\n",
            "  \"errors\": {{\n{errors}\n  }},\n",
            "  \"layouts\": {{\n",
            "    \"Session\": {{\"size\": {session_size}, \"fields\": {{\"actions\": {s_actions}, \"owner\": {s_owner}, \"key\": {s_key}, \"expires_at\": {s_expires}}}}},\n",
            "    \"Slot\": {{\"size\": {slot_size}, \"fields\": {{\"value\": {v}, \"confidence\": {c}, \"publish_time\": {p}, \"sequence\": {q}}}}}\n",
            "  }},\n",
            "  \"inputs\": {{\"owner\": \"{owner}\", \"sessionKey\": \"{key}\", \"validator\": \"{validator}\", \"mint\": \"{mint}\", \"expiresAt\": \"{expires}\", \"actions\": {actions}, \"openSessionOpcode\": {open_op}, \"closeSessionOpcode\": {close_op}, \"openOpcode\": {open_opcode}, \"settleOpcode\": {settle_opcode}, \"boardNonce\": \"{board_nonce}\"}},\n",
            "  \"spl\": {spl},\n",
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
        board_nonce = hex(&NONCE),
        spl = other.inputs,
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
