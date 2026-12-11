#![cfg(feature = "runtime-tests")]
//! MagicBlock's ephemeral SPL program as it ships, in LiteSVM with the real
//! ephemeral SPL, delegation and permission programs, their Solana side:
//! what a stranger may do to another owner's ephemeral token account
//! (eata), and the layout of `CloseEphemeralAta` it takes.
//! The binaries come from `ESPL_SO`, `DLP_SO` and `PERMISSION_SO`, else from
//! the validator package (`@magicblock-labs/ephemeral-validator` 2.0.3 here,
//! whose eSPL program is the one Broker dumped from devnet). Re-run it
//! against any build MagicBlock ships, dumped with `solana program dump`:
//!
//! ```text
//! ESPL_SO=<espl.so> DLP_SO=<dlp.so> PERMISSION_SO=<acl.so> REQUIRE_REAL_DLP=1 \
//!   cargo test -p sealed --features runtime-tests --test espl_deployed
//! ```
//!
//! Each stranger test asserts that the stranger SUCCEEDS: that is what the
//! README's eSPL rules are written for. A build that refuses the stranger
//! fails them, and the rules can then be relaxed. LiteSVM has none of a
//! cluster's configuration accounts, so a live setting could still refuse
//! what passes here.

use rollup_kit::per::{acl, spl};
use rollup_kit_test::*;
use sealed::{opcode::CLOSE_TOKEN_ACCOUNT, CUSTODY_SEED, ID};

/// A validator nobody runs.
const NOBODY: [u8; 32] = [0xAB; 32];
const VALIDATOR: [u8; 32] = [7; 32];
const MINT: Address = Address::new_from_array([2; 32]);
const UNIT: u64 = 1_000_000;

fn espl(data: Vec<u8>, accounts: Vec<AccountMeta>) -> Instruction {
    Instruction {
        program_id: ESPL_PROGRAM,
        accounts,
        data,
    }
}
fn eata(owner: &Address) -> Address {
    spl::EphemeralAta::find_pda(owner, &MINT).0
}
fn vault() -> Address {
    spl::GlobalVault::find_pda(&MINT).0
}
/// The delegation program's accounts for `account`, owned by `owner_program`.
fn delegation(account: &Address, owner_program: &Address) -> [Address; 3] {
    let dlp =
        |tag: &[u8]| Address::find_program_address(&[tag, account.as_ref()], &DELEGATION_PROGRAM).0;
    [
        Address::find_program_address(&[b"buffer", account.as_ref()], owner_program).0,
        dlp(b"delegation"),
        dlp(b"delegation-metadata"),
    ]
}

/// `InitializeEphemeralAta` (0): `[eata (w), payer (s,w), owner, mint, system]`.
fn open(payer: &Address, owner: &Address) -> Instruction {
    espl(
        vec![0],
        vec![w(eata(owner)), ws(*payer), r(*owner), r(MINT), r(SYSTEM)],
    )
}
/// `DepositSplTokens` (2): `[eata (w), vault, mint, source (w), vault's token account (w), authority (s), token program]`.
fn deposit(env: &Env, owner: &Address, amount: u64) -> Instruction {
    let mut data = vec![2];
    data.extend_from_slice(&amount.to_le_bytes());
    let accounts = vec![
        w(eata(owner)),
        r(vault()),
        r(MINT),
        w(env.ata(owner, &MINT)),
        w(env.ata(&vault(), &MINT)),
        rs(*owner),
        r(TOKEN_PROGRAM),
    ];
    espl(data, accounts)
}
/// `WithdrawSplTokens` (3) as the deployed program takes it, the owner first.
fn withdraw(env: &Env, owner: &Address, amount: u64) -> Instruction {
    let mut data = vec![3];
    data.extend_from_slice(&amount.to_le_bytes());
    let accounts = vec![
        rs(*owner),
        w(eata(owner)),
        r(vault()),
        r(MINT),
        w(env.ata(&vault(), &MINT)),
        w(env.ata(owner, &MINT)),
        r(TOKEN_PROGRAM),
    ];
    espl(data, accounts)
}
/// `DelegateEphemeralAta` (4) of `owner`'s eata, paid by `payer` (writable,
/// as the deployed program needs), to `validator`.
fn delegate(payer: &Address, owner: &Address, validator: [u8; 32]) -> Instruction {
    let e = eata(owner);
    let [buffer, record, metadata] = delegation(&e, &ESPL_PROGRAM);
    let mut data = vec![4];
    data.extend_from_slice(&validator);
    espl(
        data,
        vec![
            ws(*payer),
            w(e),
            r(ESPL_PROGRAM),
            w(buffer),
            w(record),
            w(metadata),
            r(DELEGATION_PROGRAM),
            r(SYSTEM),
        ],
    )
}
/// `CreateEphemeralAtaPermission` (6) on `owner`'s eata, paid by `payer`.
fn permit(payer: &Address, owner: &Address, flag: u8) -> Instruction {
    let e = eata(owner);
    let permission = acl::permission_pda_from_permissioned_account(&e);
    espl(
        vec![6, flag],
        vec![
            w(e),
            w(permission),
            ws(*payer),
            r(SYSTEM),
            r(PERMISSION_PROGRAM),
        ],
    )
}
/// `DelegateEphemeralAtaPermission` (7): that permission to `validator`.
fn delegate_permission(payer: &Address, owner: &Address, validator: [u8; 32]) -> Instruction {
    let e = eata(owner);
    let permission = acl::permission_pda_from_permissioned_account(&e);
    let [buffer, record, metadata] = delegation(&permission, &PERMISSION_PROGRAM);
    let accounts = vec![
        rs(*payer),
        w(e),
        r(PERMISSION_PROGRAM),
        w(permission),
        r(SYSTEM),
        w(buffer),
        w(record),
        w(metadata),
        r(DELEGATION_PROGRAM),
        r(Address::new_from_array(validator)),
    ];
    espl(vec![7], accounts)
}
fn balance(env: &Env, owner: &Address) -> u64 {
    let data = env.data(&eata(owner));
    u64::from_le_bytes(data[64..72].try_into().unwrap())
}

/// The real programs and the token program's vault for the mint; `None`
/// (skipped) when a binary is missing, unless `REQUIRE_REAL_DLP` is set.
fn world() -> Option<Env> {
    let mut env = Env::new(ID, program_so!("sealed"));
    if !env.load_delegation_program() || !env.load_espl_programs() {
        eprintln!("skipped: no delegation, ephemeral SPL or permission program binary (DLP_SO, ESPL_SO, PERMISSION_SO)");
        return None;
    }
    env.create_mint(MINT, 6);
    let v = vault();
    let accounts = vec![
        w(v),
        ws(env.payer.pubkey()),
        r(MINT),
        w(spl::EphemeralAta::find_pda(&v, &MINT).0),
        w(env.ata(&v, &MINT)),
        r(TOKEN_PROGRAM),
        r(ATA_PROGRAM),
        r(SYSTEM),
    ];
    env.send_payer(espl(vec![1], accounts))
        .expect("the program's vault for the mint");
    Some(env)
}

/// A funded wallet holding 100 of the mint.
fn holder(env: &mut Env) -> Keypair {
    let keypair = env.funded(Keypair::new());
    env.mint_to(&MINT, &keypair.pubkey(), 100 * UNIT);
    keypair
}

#[test]
fn the_programs_are_at_the_official_crates_addresses() {
    assert_eq!(ESPL_PROGRAM, spl::ESPL_TOKEN_PROGRAM_ID);
    assert_eq!(PERMISSION_PROGRAM, acl::PERMISSION_PROGRAM_ID);
}

/// A stranger opens an owner's eata, and once it holds a balance, delegates
/// it to a validator nobody runs: only that validator could ever hand it
/// back, so the owner cannot withdraw on Solana again.
#[test]
fn a_stranger_delegates_anyones_eata_balance_and_all() {
    let Some(mut env) = world() else { return };
    let alice = holder(&mut env);
    let mallory = env.funded(Keypair::new());
    let (a, m) = (alice.pubkey(), mallory.pubkey());
    env.send(open(&m, &a), &[&mallory])
        .expect("a stranger opens alice's eata");
    env.send(deposit(&env, &a, 10 * UNIT), &[&alice])
        .expect("alice deposits 10");
    env.send(delegate(&m, &a, NOBODY), &[&mallory]).expect(
        "a stranger delegates alice's eata (if this build refuses, re-check the README's eSPL rules)",
    );
    assert!(env.is_delegated(&eata(&a)));
    assert_eq!(balance(&env, &a), 10 * UNIT, "her balance went with it");
    assert!(
        env.send(withdraw(&env, &a, 10 * UNIT), &[&alice]).is_err(),
        "she cannot take it out on Solana"
    );
    assert_eq!(env.token_balance(&env.ata(&a, &MINT)), 90 * UNIT);
}

/// What an owner can still rely on: an eata that is already delegated
/// cannot be delegated again, so depositing and delegating in one
/// transaction leaves a stranger no moment to delegate it elsewhere.
#[test]
fn an_eata_deposited_and_delegated_in_one_transaction_leaves_no_window() {
    let Some(mut env) = world() else { return };
    let bob = holder(&mut env);
    let mallory = env.funded(Keypair::new());
    let (b, m) = (bob.pubkey(), mallory.pubkey());
    let at_once = [
        open(&b, &b),
        deposit(&env, &b, 10 * UNIT),
        delegate(&b, &b, VALIDATOR),
    ];
    env.send_all(&at_once, &[&bob])
        .expect("open, deposit and delegate in one transaction");
    assert!(env.is_delegated(&eata(&b)));
    assert!(
        env.send(delegate(&m, &b, NOBODY), &[&mallory]).is_err(),
        "a delegated eata is not delegated again"
    );
}

/// A stranger gives another owner's eata a permission (flag 0) and
/// delegates that permission, whether the eata is on Solana or already
/// delegated: the private rollup's door then answers for it as the
/// stranger's permission says (Broker: the escrow vanished from reads and
/// every transaction touching it got HTTP 403). Any flag but 0 needs the
/// owner as payer.
#[test]
fn a_stranger_puts_a_permission_on_anyones_eata() {
    let Some(mut env) = world() else { return };
    let mallory = env.funded(Keypair::new());
    let m = mallory.pubkey();
    for delegated in [false, true] {
        let owner = holder(&mut env);
        let o = owner.pubkey();
        env.send(open(&o, &o), &[&owner])
            .expect("the owner opens her eata");
        env.send(deposit(&env, &o, 10 * UNIT), &[&owner])
            .expect("and deposits");
        if delegated {
            env.send(delegate(&o, &o, VALIDATOR), &[&owner])
                .expect("and delegates it herself");
        }
        assert!(
            env.send(permit(&m, &o, 1), &[&mallory]).is_err(),
            "flag 1 from a stranger"
        );
        env.send(permit(&m, &o, 0), &[&mallory]).expect(
            "a stranger's permission, flag 0 (if this build refuses, re-check the README's eSPL rules)",
        );
        let permission = acl::permission_pda_from_permissioned_account(&eata(&o));
        assert_eq!(env.owner(&permission), Some(PERMISSION_PROGRAM));
        env.send(delegate_permission(&m, &o, VALIDATOR), &[&mallory])
            .expect("and the stranger delegates it");
        assert!(env.is_delegated(&permission), "delegated eata: {delegated}");
    }
    // The same call with flag 1 is the owner's to make.
    let owner = holder(&mut env);
    let o = owner.pubkey();
    env.send(open(&o, &o), &[&owner]).expect("an eata");
    env.send(permit(&o, &o, 1), &[&owner])
        .expect("the owner's own permission, flag 1");
}

/// `CloseEphemeralAta` (10) as the kit builds it (`per::spl`): `[owner
/// (s), eata (w), recipient (w)]`.
fn close(owner: &Address, recipient: &Address) -> Instruction {
    espl(vec![10], vec![rs(*owner), w(eata(owner)), w(*recipient)])
}

/// The deployed program closes an empty eata its owner signs for, the rent
/// to whoever the owner names, and refuses one holding a balance and the
/// official builder's layout (the owner read-only, a payer signing third).
/// The custodian of `examples/sealed` closes its own through the kit's
/// builder by CPI.
#[test]
fn close_ephemeral_ata_takes_the_owner_signing_and_an_empty_eata() {
    let Some(mut env) = world() else { return };
    let alice = holder(&mut env);
    let payer = env.funded(Keypair::new());
    let (a, p) = (alice.pubkey(), payer.pubkey());
    env.send(open(&p, &a), &[&payer])
        .expect("an eata for alice");
    let rent = env.lamports(&eata(&a));
    env.send(deposit(&env, &a, 10 * UNIT), &[&alice])
        .expect("alice deposits");
    assert!(
        env.send(close(&a, &p), &[&alice]).is_err(),
        "an eata holding a balance stays"
    );
    env.send(withdraw(&env, &a, 10 * UNIT), &[&alice])
        .expect("alice takes it out");
    let official = espl(vec![10], vec![r(a), w(eata(&a)), ws(p)]);
    assert!(
        env.send(official, &[&payer]).is_err(),
        "the official builder's layout"
    );
    let before = env.lamports(&p);
    env.send(close(&a, &p), &[&alice])
        .expect("alice closes her empty eata, the rent to the payer");
    assert!(!env.exists(&eata(&a)));
    assert_eq!(env.lamports(&p), before + rent);

    // The custodian, a PDA of the program, by CPI.
    let custodian = Address::find_program_address(&[CUSTODY_SEED], &ID).0;
    env.send(open(&p, &custodian), &[&payer])
        .expect("an eata for the custodian");
    let accounts = vec![r(custodian), w(eata(&custodian)), w(p), r(ESPL_PROGRAM)];
    let before = env.lamports(&p);
    env.send_payer(env.ix(vec![CLOSE_TOKEN_ACCOUNT], accounts))
        .expect("CloseTokenAccount");
    assert!(!env.exists(&eata(&custodian)));
    assert_eq!(env.lamports(&p), before + rent);
}
