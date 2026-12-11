// Spike 3: ephemeral token accounts (eata) end to end on a local private
// rollup. Tokens go into the ephemeral SPL program's vault, into the
// rollup, move there, come back and are withdrawn, two ways at once:
//
// * a wallet (Alice), through rollup-kit-web's builders;
// * the custodian of `examples/sealed`, a PDA that is never created or
//   delegated, through rollup_kit::per::spl by CPI (OpenTokenAccount,
//   DelegateTokenAccount, ReleaseTokenAccount, WithdrawTokens,
//   CloseTokenAccount).
//
// Every step is checked on Solana and in the rollup. Local only: fresh keys
// and local airdrops.
//
//   SEALED_PROGRAM_ID=<id> cargo build-sbf --manifest-path examples/sealed/Cargo.toml --features bpf-entrypoint --sbf-out-dir <dir>
//   LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh "<id>=<dir>/sealed.so" -- node scripts/spike-espl.mjs --program <id> --send
import { address, generateKeyPairSigner, getProgramDerivedAddress, lamports } from "@solana/kit";
import {
  addressBytes,
  closeEphemeralAta,
  Data,
  decodeEata,
  decodeGlobalVault,
  delegateEphemeralAta,
  DELEGATION_PROGRAM_ID,
  delegationPdas,
  depositSplTokens,
  EATA_SIZE,
  eataPda,
  EPHEMERAL_SPL_PROGRAM_ID,
  GLOBAL_VAULT_SIZE,
  globalVaultPda,
  globalVaultTokenPda,
  initializeEphemeralAta,
  initializeGlobalVault,
  instruction,
  MAGIC_CONTEXT_ID,
  MAGIC_PROGRAM_ID,
  pda,
  r,
  rs,
  SYSTEM_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  undelegateEphemeralAta,
  w,
  withdrawSplTokens,
  ws,
} from "../dist/index.js";
import { accountBytes, banner, createMint, createTokenAccount, login, mintTo, options, rpcFor, send } from "./lib.mjs";

const OP = { OPEN_TOKEN_ACCOUNT: 7, DELEGATE_TOKEN_ACCOUNT: 8, RELEASE_TOKEN_ACCOUNT: 9, WITHDRAW_TOKENS: 10, CLOSE_TOKEN_ACCOUNT: 12 };

const o = options({ program: process.env.SEALED_PROGRAM_ID, door: "http://127.0.0.1:6699" });
o.l1 = o.get("l1") ?? "http://127.0.0.1:8899";
o.er = o.get("er") ?? "http://127.0.0.1:7799";
o.validator ??= "mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev";
banner(o, "rollup-kit spike 3: ephemeral token accounts (local private rollup)");
if (!o.program) throw new Error("--program <sealed program id> (or SEALED_PROGRAM_ID)");
if (!/127\.0\.0\.1|localhost/.test(o.l1 + o.er + o.door)) throw new Error("this spike only runs against local validators");
if (!o.send) {
  console.log("needs --send: it only ever talks to the local validators above");
  process.exit(0);
}

const program = address(o.program);
const validator = address(o.validator);
const [l1, er] = [rpcFor(o.l1), rpcFor(o.er)];
const quiet = () => {};

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check, timeoutMs = 30_000) {
  const started = Date.now();
  for (;;) {
    const value = await check().catch(() => null);
    if (value) return { value, ms: Date.now() - started };
    if (Date.now() - started > timeoutMs) return { value: null, ms: timeoutMs, timedOut: true };
    await wait(200);
  }
}
const results = [];
function check(name, pass, detail = "") {
  results.push({ check: name, pass: !!pass });
  console.log(`${pass ? "PASS" : "FAIL"}  ${name}${detail ? `  (${String(detail).slice(0, 240)})` : ""}`);
}
/** The refusal's first line, or null if it was accepted. `lastRefusal` keeps the whole error. */
let lastRefusal = null;
async function refused(label, rpc, instructions, payer) {
  try {
    // The door gives nobody a transaction's logs; read them on the rollup's own port.
    await send(o, rpc, label, instructions, payer, [], quiet, er);
    return null;
  } catch (error) {
    lastRefusal = error;
    return String(error.message).split("\n")[0];
  }
}
async function funded() {
  const signer = await generateKeyPairSigner();
  const signature = await l1.requestAirdrop(signer.address, lamports(5_000_000_000n)).send();
  await until(async () => (await l1.getSignatureStatuses([signature]).send()).value[0]?.confirmationStatus === "confirmed");
  return signer;
}
const bumpOf = async (seeds) => (await getProgramDerivedAddress({ programAddress: EPHEMERAL_SPL_PROGRAM_ID, seeds }))[1];
/** An SPL token account's balance (`amount` at byte 64), or null. */
const balance = async (rpc, account) => {
  const a = await accountBytes(rpc, account);
  return a && a.data.length >= 72 ? new DataView(a.data.buffer, a.data.byteOffset).getBigUint64(64, true) : null;
};
/** An eata as Solana holds it: its owner program, size, bump byte and, while the token program holds it, its fields. */
const eataOn = async (rpc, account) => {
  const a = await accountBytes(rpc, account);
  if (!a) return null;
  const fields = a.owner === EPHEMERAL_SPL_PROGRAM_ID && a.data.length === EATA_SIZE ? decodeEata(a.data) : {};
  return { program: a.owner, length: a.data.length, bump: a.data[72], ...fields };
};

const admin = await funded();
const alice = await funded();
const mint = await createMint(o, l1, admin, 6, quiet);
const aliceAta = await mintTo(o, l1, admin, mint, alice.address, 1_000_000_000n, quiet);
const custodian = await pda(program, ["custody"]);
// The rollup shows a delegated eata's balance at its owner's associated
// token account only if that account exists on Solana when the rollup
// first loads it: open it before delegating.
const custodianAta = await createTokenAccount(o, l1, admin, custodian, mint, quiet);
const [aliceEata, custodianEata] = [await eataPda(alice.address, mint), await eataPda(custodian, mint)];
const [vault, vaultToken] = [await globalVaultPda(mint), await globalVaultTokenPda(mint)];
console.log(`      mint ${mint}, Alice ${alice.address}, custodian ${custodian}`);

// 1. The program's vault for the mint, once per mint.
await send(o, l1, "L1 InitializeGlobalVault", [await initializeGlobalVault({ payer: admin.address, mint })], admin);
const vaultAccount = await accountBytes(l1, vault);
const vaultFields = vaultAccount?.data.length === GLOBAL_VAULT_SIZE ? decodeGlobalVault(vaultAccount.data) : {};
check(
  `the vault is ${GLOBAL_VAULT_SIZE} bytes: its mint, its token account (the vault's associated one), its bump`,
  vaultAccount?.owner === EPHEMERAL_SPL_PROGRAM_ID && vaultFields.mint === mint && vaultFields.tokenAccount === vaultToken && vaultAccount.data[64] === (await bumpOf([addressBytes(mint)])),
  `${vaultAccount?.data.length} bytes, owner ${vaultAccount?.owner}`,
);

// 2. An eata each: Alice's through the TypeScript builder, the custodian's
// through the program (the official Rust builder, by CPI).
await send(o, l1, "L1 InitializeEphemeralAta for Alice", [await initializeEphemeralAta({ payer: admin.address, owner: alice.address, mint })], admin);
await send(o, l1, "L1 OpenTokenAccount (the custodian's eata, by CPI)", [
  instruction(program, new Data(OP.OPEN_TOKEN_ACCOUNT), [ws(admin.address), r(custodian), w(custodianEata), r(mint), r(SYSTEM_PROGRAM_ID), r(EPHEMERAL_SPL_PROGRAM_ID)]),
], admin);
for (const [who, owner, eata] of [["Alice's", alice.address, aliceEata], ["the custodian's", custodian, custodianEata]]) {
  const e = await eataOn(l1, eata);
  check(
    `${who} eata is ${EATA_SIZE} bytes: its owner, the mint, amount 0, its bump at byte 72`,
    e?.program === EPHEMERAL_SPL_PROGRAM_ID && e.owner === owner && e.mint === mint && e.amount === 0n && e.bump === (await bumpOf([addressBytes(owner), addressBytes(mint)])),
    `${e?.length} bytes`,
  );
}

// 3. Deposits (the official layout): Alice puts 300 in her own eata and
// 200 in the custodian's.
await send(o, l1, "L1 DepositSplTokens 300 to Alice's eata, 200 to the custodian's", [
  await depositSplTokens({ authority: alice.address, owner: alice.address, mint, source: aliceAta, amount: 300_000_000n }),
  await depositSplTokens({ authority: alice.address, owner: custodian, mint, source: aliceAta, amount: 200_000_000n }),
], alice);
check(
  "the eatas hold 300 and 200, the vault 500, Alice's account 500",
  (await eataOn(l1, aliceEata))?.amount === 300_000_000n && (await eataOn(l1, custodianEata))?.amount === 200_000_000n && (await balance(l1, vaultToken)) === 500_000_000n && (await balance(l1, aliceAta)) === 500_000_000n,
);

// 4. Delegation: Alice's eata through the TypeScript builder, the
// custodian's through the program (the kit's builder: the payer writable).
await send(o, l1, "L1 DelegateEphemeralAta (Alice's)", [await delegateEphemeralAta({ payer: alice.address, owner: alice.address, mint, validator })], alice);
const tail = await delegationPdas(custodianEata, EPHEMERAL_SPL_PROGRAM_ID);
await send(o, l1, "L1 DelegateTokenAccount (the custodian's, by CPI)", [
  instruction(program, new Data(OP.DELEGATE_TOKEN_ACCOUNT).key(validator), [
    ws(admin.address), w(custodianEata), r(EPHEMERAL_SPL_PROGRAM_ID), w(tail.buffer), w(tail.record), w(tail.metadata), r(DELEGATION_PROGRAM_ID), r(SYSTEM_PROGRAM_ID),
  ]),
], admin);
check("both eatas are delegated on Solana", (await eataOn(l1, aliceEata))?.program === DELEGATION_PROGRAM_ID && (await eataOn(l1, custodianEata))?.program === DELEGATION_PROGRAM_ID);

// 5. In the rollup the balances show at the owners' associated accounts,
// and move with an ordinary token transfer sent through the door.
const shown = await until(async () => (await balance(er, aliceAta)) === 300_000_000n && (await balance(er, custodianAta)) === 200_000_000n);
check("the rollup shows 300 at Alice's token account and 200 at the custodian's", !shown.timedOut, `after ${shown.ms} ms`);
const door = rpcFor(`${o.door}/?token=${await login(o.door, alice)}`);
await send(o, door, "ER transfer 120 from Alice to the custodian (through the door)", [
  instruction(TOKEN_PROGRAM_ID, new Data(3).u64(120_000_000n), [w(aliceAta), w(custodianAta), rs(alice.address)]),
], alice);
check("after the transfer the rollup shows 180 and 320", (await balance(er, aliceAta)) === 180_000_000n && (await balance(er, custodianAta)) === 320_000_000n);
check("and Solana's eatas still say 300 and 200 (nothing committed)", (await eataOn(l1, aliceEata))?.program === DELEGATION_PROGRAM_ID && (await balance(l1, aliceAta)) === 500_000_000n);

// 6. Back to Solana. Only an eata's owner may undelegate it.
const stolen = await refused("ER Alice undelegates the custodian's eata", door, [
  instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(5), [rs(alice.address), w(custodianAta), r(custodianEata), w(MAGIC_CONTEXT_ID), r(MAGIC_PROGRAM_ID)]),
], alice);
check("a wallet cannot undelegate another owner's eata", /InvalidSeeds/.test(stolen ?? ""), stolen ?? "it was accepted");
const doorLogs = lastRefusal?.logs ?? [];
check("the refusal sent through the door comes with its logs, read on the rollup's own port", doorLogs.some((line) => /derived_pda|InvalidSeeds|invalid seeds/i.test(line)), doorLogs.find((line) => /failed/.test(line)) ?? `${doorLogs.length} log lines`);
await send(o, door, "ER ReleaseTokenAccount (the custodian signs by CPI)", [
  instruction(program, new Data(OP.RELEASE_TOKEN_ACCOUNT), [r(custodian), w(custodianAta), r(custodianEata), w(MAGIC_CONTEXT_ID), r(MAGIC_PROGRAM_ID), r(EPHEMERAL_SPL_PROGRAM_ID)]),
], alice);
await send(o, door, "ER UndelegateEphemeralAta (Alice's)", [await undelegateEphemeralAta({ owner: alice.address, mint })], alice);
const back = await until(async () => (await eataOn(l1, aliceEata))?.amount === 180_000_000n && (await eataOn(l1, custodianEata))?.amount === 320_000_000n);
check("both eatas are the token program's again on Solana, holding 180 and 320", !back.timedOut, `after ${back.ms} ms`);

// 7. Withdrawals. The official Rust layout (its signer sixth) is refused;
// the owner first is paid.
const official = await refused("L1 WithdrawSplTokens in the official crate's order", l1, [
  instruction(EPHEMERAL_SPL_PROGRAM_ID, new Data(3).u64(1n), [w(aliceEata), r(vault), r(mint), w(vaultToken), w(aliceAta), rs(alice.address), r(TOKEN_PROGRAM_ID)]),
], alice);
check("a withdrawal with the owner sixth (the official Rust builder's order) is refused", official !== null, official ?? "it was accepted");
await send(o, l1, "L1 WithdrawSplTokens 180 (Alice, owner first)", [await withdrawSplTokens({ owner: alice.address, mint, amount: 180_000_000n })], alice);
await send(o, l1, "L1 WithdrawTokens 320 (the custodian signs by CPI)", [
  instruction(program, new Data(OP.WITHDRAW_TOKENS).u64(320_000_000n), [
    r(custodian), w(custodianEata), r(vault), r(mint), w(vaultToken), w(custodianAta), r(TOKEN_PROGRAM_ID), r(EPHEMERAL_SPL_PROGRAM_ID),
  ]),
], admin);
const [aliceEnd, custodianEnd, vaultEnd] = [await balance(l1, aliceAta), await balance(l1, custodianAta), await balance(l1, vaultToken)];
check("Alice holds 680, the custodian's account 320, the vault 0: all 1,000 accounted for", aliceEnd === 680_000_000n && custodianEnd === 320_000_000n && vaultEnd === 0n, `${aliceEnd}, ${custodianEnd}, ${vaultEnd}`);
check("both eatas are empty", (await eataOn(l1, aliceEata))?.amount === 0n && (await eataOn(l1, custodianEata))?.amount === 0n);

// 8. Closing them, the owner signing (the official Rust builder makes a
// payer sign instead): Alice's through the TypeScript builder, the
// custodian's by CPI. Their rent goes to an address that held nothing.
const rentOf = async (account) => (await accountBytes(l1, account))?.lamports ?? 0n;
const rent = (await rentOf(aliceEata)) + (await rentOf(custodianEata));
const sink = (await generateKeyPairSigner()).address;
await send(o, l1, "L1 CloseEphemeralAta (Alice's, empty)", [await closeEphemeralAta({ owner: alice.address, mint, recipient: sink })], alice);
await send(o, l1, "L1 CloseTokenAccount (the custodian's, by CPI)", [
  instruction(program, new Data(OP.CLOSE_TOKEN_ACCOUNT), [r(custodian), w(custodianEata), w(sink), r(EPHEMERAL_SPL_PROGRAM_ID)]),
], admin);
check(
  "both eatas are closed and their rent paid to the recipient the owners named",
  (await accountBytes(l1, aliceEata)) === null && (await accountBytes(l1, custodianEata)) === null && (await rentOf(sink)) === rent,
  `${await rentOf(sink)} lamports`,
);

const failed = results.filter((x) => !x.pass);
console.log(`\n${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
