// Spike 2, second half: does a scheduled crank fire on its own, and does a
// randomness request get its callback, on a real rollup? Runs
// `examples/sealed` (Init, Schedule, Tick, Draw, OnDraw) against a local
// Solana validator and MagicBlock's rollup with Hydra's crank runner and the
// VRF oracle beside them. Local only: fresh keys and local airdrops.
//
//   SEALED_PROGRAM_ID=<id> cargo build-sbf --manifest-path examples/sealed/Cargo.toml --features bpf-entrypoint --sbf-out-dir <dir>
//   LOCAL_ROLLUP_CRANKER=1 scripts/local-rollup.sh "<id>=<dir>/sealed.so" -- \
//     node scripts/spike-cranks.mjs --program <id> --send
//
// The crank's first run is one interval after Schedule, and the script
// checks that each run lands no earlier than its own interval, from the
// slots of the rollup's own transactions. Then it cancels the finished
// crank, schedules one that runs forever and cancels that, checking the
// rent comes back to the book and the runs stop.
//
// Randomness: inside the rollup a wallet cannot pay for a request. Accounts
// the rollup does not own are read-only there, so the VRF program's fee
// transfer fails with "Account is immutable" (seen 10 Dec 2026). The script
// checks that this is still so. A program that needs randomness either asks
// on Solana before it delegates (Chit), or pays from a delegated PDA.
import { address, generateKeyPairSigner, lamports } from "@solana/kit";
import {
  addressBytes,
  crankPda,
  crankSeed,
  Data,
  DELEGATION_PROGRAM_ID,
  delegationTail,
  HYDRA_EPHEMERAL_PROGRAM_ID,
  instruction,
  MAGIC_PROGRAM_ID,
  MAGIC_VAULT_ID,
  newNonce,
  pda,
  r,
  SYSTEM_PROGRAM_ID,
  w,
  ws,
  rs,
} from "../dist/index.js";
import { accountBytes, banner, options, rpcFor, send } from "./lib.mjs";

const VRF_PROGRAM_ID = address("Vrf1RNUjXmQGjmQrQLvJHs9SNkvDJEsRVFPkfSQUwGz");
const INSTRUCTIONS_SYSVAR = address("Sysvar1nstructions1111111111111111111111111");
const SLOT_HASHES_SYSVAR = address("SysvarS1otHashes111111111111111111111111111");
const CRANK_SEED = new TextEncoder().encode("sealed-tick-00000000000000000000");
const OP = { INIT: 0, SCHEDULE: 3, TICK: 4, DRAW: 5, ON_DRAW: 6, CANCEL: 11 };

const o = options({
  program: process.env.SEALED_PROGRAM_ID,
  queue: "Sc9MJUngNbQXSXGP3F67KvKwVnhaYn6kcioxXNVowYT",
  interval: "20",
  runs: "5",
});
o.l1 = o.get("l1") ?? "http://127.0.0.1:8899";
o.er = o.get("er") ?? "http://127.0.0.1:7799";
o.validator ??= "mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev";
banner(o, "rollup-kit spike 2b: crank, and who can pay for randomness (local rollup)");
if (!o.program) throw new Error("--program <sealed program id> (or SEALED_PROGRAM_ID)");
if (!/127\.0\.0\.1|localhost/.test(o.l1 + o.er)) throw new Error("this spike only runs against local validators");
if (!o.send) {
  console.log("needs --send: it only ever talks to the local validators above");
  process.exit(0);
}

const program = address(o.program);
const validator = address(o.validator);
const [l1, er] = [rpcFor(o.l1), rpcFor(o.er)];
const runs = BigInt(o.runs);

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check, timeoutMs) {
  const started = Date.now();
  for (;;) {
    const value = await check().catch(() => null);
    if (value) return { value, ms: Date.now() - started };
    if (Date.now() - started > timeoutMs) return { value: null, ms: timeoutMs, timedOut: true };
    await wait(250);
  }
}
const results = [];
function check(name, pass, detail = "") {
  results.push({ check: name, pass: !!pass });
  console.log(`${pass ? "PASS" : "FAIL"}  ${name}${detail ? `  (${String(detail).slice(0, 220)})` : ""}`);
}
async function refused(label, rpc, instructions, payer) {
  try {
    await send(o, rpc, label, instructions, payer, [], () => {});
    return null;
  } catch (error) {
    return String(error.message).split("\n")[0];
  }
}

async function funded() {
  const signer = await generateKeyPairSigner();
  const signature = await l1.requestAirdrop(signer.address, lamports(5_000_000_000n)).send();
  await until(async () => (await l1.getSignatureStatuses([signature]).send()).value[0]?.confirmationStatus, 30_000);
  return signer;
}

const u64 = (data, offset) => new DataView(data.buffer, data.byteOffset, data.byteLength).getBigUint64(offset, true);
const zero = (bytes) => bytes.every((b) => b === 0);
// Book: ticks @64, crank @72..104, randomness @104..136.
const readBook = async (rpc) => {
  const a = await accountBytes(rpc, book);
  return a && a.data.length >= 136 ? { owner: a.owner, ticks: u64(a.data, 64), crank: a.data.slice(72, 104), randomness: a.data.slice(104, 136) } : null;
};

const payer = await funded();
const book = await pda(program, ["book"]);
// Each Schedule names a fresh nonce, the last 8 bytes of the crank's seed,
// so nobody can know the crank's address before it exists; the book keeps
// the address.
let nonce = newNonce();
let crank = await crankPda(book, crankSeed(CRANK_SEED, nonce));
const identity = await pda(program, ["identity"]);

await send(o, l1, "L1 Init (delegates the book)", [
  instruction(program, new Data(OP.INIT).key(validator), [ws(payer.address), w(book), r(SYSTEM_PROGRAM_ID), ...(await delegationTail(book, program))]),
], payer);
check("book is delegated on L1", (await accountBytes(l1, book))?.owner === DELEGATION_PROGRAM_ID);
const cloned = await until(async () => (await readBook(er))?.owner === program, 30_000);
check("rollup sees the book as the program's", !cloned.timedOut);

const tick = instruction(program, new Data(OP.TICK), [w(book), r(INSTRUCTIONS_SYSVAR)]);
const direct = await refused("ER Tick sent by a wallet", er, [tick], payer);
check("Tick from a wallet instead of the crank is refused", direct !== null, direct ?? "it was accepted");

// Crank: Tick every `interval` rollup slots, `runs` times, sponsored by the
// book, the first run one interval after Schedule.
const scheduled = await send(o, er, `ER Schedule (every ${o.interval} slots, ${o.runs} runs)`, [
  instruction(program, new Data(OP.SCHEDULE).raw(nonce).u64(o.interval).u64(o.runs), [
    w(book), w(crank), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(HYDRA_EPHEMERAL_PROGRAM_ID), r(INSTRUCTIONS_SYSVAR),
  ]),
], payer);
const scheduledAt = (await er.getSignatureStatuses([scheduled.signature]).send()).value[0]?.slot;
const crankAccount = await accountBytes(er, crank);
check("the crank exists in the rollup, owned by Hydra", crankAccount?.owner === HYDRA_EPHEMERAL_PROGRAM_ID, `${crankAccount?.data.length} bytes, owner ${crankAccount?.owner}`);
check("the book records its crank", (await readBook(er))?.crank.every((b, i) => b === addressBytes(crank)[i]));
const fired = await until(async () => ((await readBook(er))?.ticks ?? 0n) >= runs, 90_000);
check(`the crank ran Tick ${runs} times on its own`, !fired.timedOut, `ticks ${(await readBook(er))?.ticks} after ${fired.ms} ms`);
await wait(5_000);
check("and stopped after its runs", (await readBook(er))?.ticks === runs, `ticks ${(await readBook(er))?.ticks}`);

// When each run landed, from the rollup's own record of the book's
// transactions. Hydra moves a crank's next run on by the interval after
// each run, so run k cannot land before Schedule's slot + (k + 1) x
// interval. With the start slot 0 the kit sent before round 4, every run
// landed in the slots straight after Schedule, one a slot.
const interval = BigInt(o.interval);
const history = await er.getSignaturesForAddress(book, { limit: 100 }).send();
const tickSlots = history
  .filter((entry) => !entry.err && scheduledAt !== undefined && entry.slot > scheduledAt)
  .map((entry) => entry.slot)
  .sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
const due = tickSlots.map((_, k) => scheduledAt + interval * BigInt(k + 1));
check(
  "one run per interval, the first one interval after Schedule, not one a slot",
  scheduledAt !== undefined && tickSlots.length === Number(runs) && tickSlots.every((slot, k) => slot >= due[k]),
  `Schedule in slot ${scheduledAt}; runs in ${tickSlots.join(", ")}; due from ${due.join(", ")}`,
);
console.log(`      each run landed ${tickSlots.map((slot, k) => slot - due[k]).join(", ")} slots after it was due`);

// Cancel: Hydra closes the crank and refunds its rent to its authority,
// here the book, a delegated account (a wallet could not take the refund
// in the rollup).
const lamportsOf = async (account) => (await accountBytes(er, account))?.lamports ?? 0n;
const crankRent = (len) => BigInt((len + 60) * 32);
const cancelIx = () => instruction(program, new Data(OP.CANCEL), [w(book), w(crank), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(HYDRA_EPHEMERAL_PROGRAM_ID)]);
const finished = await accountBytes(er, crank);
console.log(`      after its runs the crank ${finished ? `still exists (${finished.data.length} bytes)` : "is gone: Hydra closed it"}`);
let bookBefore = await lamportsOf(book);
await send(o, er, "ER Cancel (the finished crank)", [cancelIx()], payer);
const refundFinished = (await lamportsOf(book)) - bookBefore;
check(
  "Cancel of the finished crank clears it and refunds its rent to the book",
  (await accountBytes(er, crank)) === null && (await readBook(er))?.crank.every((b) => b === 0) && refundFinished === (finished ? crankRent(finished.data.length) : 0n),
  `${refundFinished} lamports back`,
);

nonce = newNonce();
crank = await crankPda(book, crankSeed(CRANK_SEED, nonce));
const forever = await send(o, er, `ER Schedule (every ${o.interval} slots, forever)`, [
  instruction(program, new Data(OP.SCHEDULE).raw(nonce).u64(o.interval), [
    w(book), w(crank), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(HYDRA_EPHEMERAL_PROGRAM_ID), r(INSTRUCTIONS_SYSVAR),
  ]),
], payer);
const foreverCrank = await accountBytes(er, crank);
const again = await until(async () => ((await readBook(er))?.ticks ?? 0n) >= runs + 2n, 30_000);
check("a forever crank at a fresh nonce runs", !again.timedOut && foreverCrank?.owner === HYDRA_EPHEMERAL_PROGRAM_ID, `ticks ${(await readBook(er))?.ticks} after ${again.ms} ms (${forever ? "scheduled" : ""})`);
bookBefore = await lamportsOf(book);
await send(o, er, "ER Cancel (the forever crank)", [cancelIx()], payer);
const refund = (await lamportsOf(book)) - bookBefore;
const ticksAtCancel = (await readBook(er))?.ticks;
check(
  "Cancel closes the running crank and refunds exactly (len + 60) x 32 lamports to the book",
  (await accountBytes(er, crank)) === null && refund === crankRent(foreverCrank.data.length),
  `${refund} lamports back for ${foreverCrank?.data.length} bytes`,
);
await wait(Number(o.interval) * 50 * 4);
check("and it runs no more", (await readBook(er))?.ticks === ticksAtCancel, `ticks ${ticksAtCancel} at Cancel, ${(await readBook(er))?.ticks} four intervals later`);

// Randomness: the program asks, the oracle answers through the VRF program.
const onDraw = instruction(program, new Data(OP.ON_DRAW).raw(new Uint8Array(32).fill(7)), [rs(payer.address), w(book)]);
const forged = await refused("ER OnDraw sent by a wallet", er, [onDraw], payer);
check("a callback forged by a wallet is refused", forged !== null, forged ?? "it was accepted");
const walletPaid = await refused("ER Draw paid by a wallet", er, [
  instruction(program, new Data(OP.DRAW).raw(crypto.getRandomValues(new Uint8Array(32))), [
    ws(payer.address), r(book), r(identity), w(address(o.queue)), r(SYSTEM_PROGRAM_ID), r(SLOT_HASHES_SYSVAR), r(VRF_PROGRAM_ID),
  ]),
], payer);
check("a wallet cannot pay for randomness inside the rollup", /Immutable/.test(walletPaid ?? ""), walletPaid ?? "it was accepted: the rollup changed, recheck the products' randomness paths");
check("and the book was not given randomness", zero((await readBook(er)).randomness));

await wait(2_000);
check("nothing reached L1 (no commit was made)", (await readBook(l1))?.ticks === 0n);

const failed = results.filter((x) => !x.pass);
console.log(`\n${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
