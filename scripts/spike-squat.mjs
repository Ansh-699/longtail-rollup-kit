// Spike 4: a stranger who sends lamports on Solana to the address of an
// account the rollup has not made yet blocks it for good (the rollup shows
// the address as a system account, and the Magic, Hydra and permission
// programs refuse to create there). At bcf32fb this spike showed it for the
// examples' fixed addresses: the counter's ["board"], the sealed crank and
// the sealed book's permission, each refused with "invalid account data for
// instruction". Now it shows the kit's answer, a nonce:
//
// * an ephemeral account (the counter's board, ["board", nonce]) and a Hydra
//   crank (the sealed crank, its seed ending with the nonce): a nonce whose
//   address a stranger funded is refused with AddressTaken (0x6B0A) before
//   anything is created, the client tries a fresh one (`withFreshNonce`),
//   and the parent keeps it; funding the address once the account exists
//   changes nothing;
// * a permission of a delegated account (the sealed book's): its address is
//   known as soon as the book exists, so no nonce helps; refused with
//   AddressTaken.
//
// Local only: fresh keys and local airdrops. The cranker runs the crank.
//
//   LOCAL_ROLLUP_CRANKER=1 scripts/local-rollup.sh "<counter id>=<dir>/counter.so@<authority.json>" "<sealed id>=<dir>/sealed.so" -- \
//     node scripts/spike-squat.mjs --counter <counter id> --sealed <sealed id> --authority <authority.json> --send
import { address, generateKeyPairSigner, getAddressDecoder, lamports } from "@solana/kit";
import {
  ADDRESS_TAKEN,
  addressBytes,
  crankPda,
  crankSeed,
  Data,
  delegationTail,
  HYDRA_EPHEMERAL_PROGRAM_ID,
  instruction,
  MAGIC_PROGRAM_ID,
  MAGIC_VAULT_ID,
  newNonce,
  pda,
  programDataPda,
  r,
  rs,
  SYSTEM_PROGRAM_ID,
  transferInstruction,
  w,
  withFreshNonce,
  ws,
} from "../dist/index.js";
import { accountBytes, banner, loadSigner, options, rpcFor, send } from "./lib.mjs";

const PERMISSION_PROGRAM_ID = address("ACLseoPoyC3cBqoUtkbjZ4aDrkurZW86v19pXz2XQnp1");
const INSTRUCTIONS_SYSVAR = address("Sysvar1nstructions1111111111111111111111111");
const CRANK_SEED = new TextEncoder().encode("sealed-tick-00000000000000000000");
const COUNTER = { INIT: 0, INIT_BOARD: 2, POST_REFERENCE: 3 };
const SEALED = { INIT: 0, SEAL: 1, SCHEDULE: 3 };
/** What the stranger sends: about the cost of the attack. */
const SQUAT = 1_000_000n;

const o = options({ counter: process.env.COUNTER_PROGRAM_ID, sealed: process.env.SEALED_PROGRAM_ID, authority: undefined });
o.l1 = o.get("l1") ?? "http://127.0.0.1:8899";
o.er = o.get("er") ?? "http://127.0.0.1:7799";
o.validator ??= "mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev";
banner(o, "rollup-kit spike 4: addresses nobody can block (local rollup)");
if (!o.counter || !o.sealed || !o.authority) throw new Error("--counter <id> --sealed <id> --authority <the counter's upgrade authority keypair>");
if (!/127\.0\.0\.1|localhost/.test(o.l1 + o.er)) throw new Error("this spike only runs against local validators");
if (!o.send) {
  console.log("needs --send: it only ever talks to the local validators above");
  process.exit(0);
}

const [counter, sealed, validator] = [address(o.counter), address(o.sealed), address(o.validator)];
const [l1, er] = [rpcFor(o.l1), rpcFor(o.er)];
const quiet = () => {};
const hex = (bytes) => Buffer.from(bytes).toString("hex");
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
  console.log(`${pass ? "PASS" : "FAIL"}  ${name}${detail ? `  (${String(detail).slice(0, 300)})` : ""}`);
}
async function airdrop(signer, amount = 5_000_000_000n) {
  const signature = await l1.requestAirdrop(signer.address, lamports(amount)).send();
  await until(async () => (await l1.getSignatureStatuses([signature]).send()).value[0]?.confirmationStatus === "confirmed");
  return signer;
}
/** The refusal of a failed send, its first line and the failing programs' log lines. */
const why = (error) => `${String(error.message).split("\n")[0]} | ${(error.logs ?? []).filter((line) => /failed|invoke \[2\]/.test(line)).join(" | ")}`;
/** A stranger sends `SQUAT` lamports to `target` on Solana. */
async function squat(stranger, target, what) {
  await send(o, l1, `L1 a stranger sends ${SQUAT} lamports to ${what}`, [transferInstruction(stranger.address, target, SQUAT)], stranger, [], quiet);
  const seen = await accountBytes(er, target);
  return seen ? `the rollup shows owner ${seen.owner}, ${seen.lamports} lamports, ${seen.data.length} bytes` : "the rollup shows nothing";
}
/**
 * Creates with `withFreshNonce`, as a client would, except that its first
 * pick is `squatted`, an address the stranger funded. Returns the nonce
 * that made it and every refusal on the way.
 */
async function createAvoiding(squatted, make) {
  const refusals = [];
  let first = true;
  const made = await withFreshNonce(async (fresh) => {
    const nonce = first ? squatted : fresh;
    first = false;
    try {
      await make(nonce);
      return nonce;
    } catch (error) {
      refusals.push({ nonce, error });
      throw error;
    }
  }).catch((error) => {
    console.log(`      creation failed for good: ${why(error)}`);
    return new Uint8Array(8);
  });
  return { made, refusals };
}

const stranger = await airdrop(await generateKeyPairSigner());

// 1. An ephemeral account: the counter's board at ["board", nonce], its
// nonce kept by the delegated sponsor.
const me = await airdrop(await loadSigner(o.authority), 10_000_000_000n);
const [config, sponsor] = await Promise.all([pda(counter, ["config"]), pda(counter, ["sponsor"])]);
const boardAt = (nonce) => pda(counter, ["board", nonce]);
const sponsorNonce = async (rpc) => (await accountBytes(rpc, sponsor))?.data.slice(24, 32);
await send(o, l1, "L1 counter Init (delegates the sponsor)", [
  instruction(counter, new Data(COUNTER.INIT).key(validator).key(me.address), [
    ws(me.address), w(config), w(sponsor), r(SYSTEM_PROGRAM_ID), r(await programDataPda(counter)), ...(await delegationTail(sponsor, counter)),
  ]),
], me, [], quiet);
check("the rollup holds the counter's sponsor", !(await until(async () => (await accountBytes(er, sponsor))?.owner === counter)).timedOut);

const taken = newNonce();
console.log(`      ${await squat(stranger, await boardAt(taken), `the board's address at nonce ${hex(taken)}`)}`);
const initBoard = async (nonce) =>
  send(o, er, `ER InitBoard at nonce ${hex(nonce)}`, [
    instruction(counter, new Data(COUNTER.INIT_BOARD).raw(nonce), [ws(me.address), r(config), w(sponsor), w(await boardAt(nonce)), r(SYSTEM_PROGRAM_ID), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID)]),
  ], me, [], quiet, er);
const boards = await createAvoiding(taken, initBoard);
const [boardRefusal] = boards.refusals;
check(
  "InitBoard at the funded address is refused with AddressTaken before the Magic program is asked",
  boards.refusals.length === 1 && boardRefusal.error.code === ADDRESS_TAKEN && !boardRefusal.error.logs.some((line) => line.includes(`${MAGIC_PROGRAM_ID} invoke`)),
  why(boardRefusal?.error ?? {}),
);
const board = await boardAt(boards.made);
const boardEr = await accountBytes(er, board);
check(
  "withFreshNonce dropped that nonce and made the board at the next",
  hex(boards.made) !== hex(taken) && boardEr?.owner === counter && boardEr.data.length === 48,
  `board ${board} at nonce ${hex(boards.made)}`,
);
check("the sponsor keeps the new nonce, so every reader finds the board", hex((await sponsorNonce(er)) ?? []) === hex(boards.made));
check("the funded address is still only the stranger's lamports", (await accountBytes(er, await boardAt(taken)))?.owner === SYSTEM_PROGRAM_ID);

// Once the board exists its address is public: funding it then on Solana
// must not reach the rollup's account.
console.log(`      ${await squat(stranger, board, "the board's address, after it was made")}`);
await wait(2_000);
const postReference = async () =>
  send(o, er, "ER PostReference after the stranger funded the board's address", [
    instruction(counter, new Data(COUNTER.POST_REFERENCE).i64(1_000_000).u64(0).i64(Math.floor(Date.now() / 1000) - 1), [rs(me.address), r(config), r(sponsor), w(board)]),
  ], me, [], quiet, er).then(() => null, (error) => why(error));
const posted = await postReference();
const after = await accountBytes(er, board);
check("the board in the rollup is untouched and takes a post", posted === null && after?.owner === counter && after.data.length === 48, posted ?? `owner ${after?.owner}, ${after?.data.length} bytes`);

// 2. A Hydra crank: the sealed example's, its seed ending with the nonce.
const payer = await airdrop(await generateKeyPairSigner());
const book = await pda(sealed, ["book"]);
const crankAt = (nonce) => crankPda(book, crankSeed(CRANK_SEED, nonce));
const readBook = async () => {
  const a = await accountBytes(er, book);
  return a && a.data.length >= 136 ? { ticks: new DataView(a.data.buffer, a.data.byteOffset).getBigUint64(64, true), crank: getAddressDecoder().decode(a.data.slice(72, 104)) } : null;
};
await send(o, l1, "L1 sealed Init (delegates the book)", [
  instruction(sealed, new Data(SEALED.INIT).key(validator), [ws(payer.address), w(book), r(SYSTEM_PROGRAM_ID), ...(await delegationTail(book, sealed))]),
], payer, [], quiet);
check("the rollup holds the book", !(await until(async () => (await accountBytes(er, book))?.owner === sealed)).timedOut);

const takenCrank = newNonce();
console.log(`      ${await squat(stranger, await crankAt(takenCrank), `the crank's address at nonce ${hex(takenCrank)}`)}`);
const schedule = async (nonce) =>
  send(o, er, `ER Schedule at nonce ${hex(nonce)} (every 20 slots, 4 runs)`, [
    instruction(sealed, new Data(SEALED.SCHEDULE).raw(nonce).u64(20).u64(4), [w(book), w(await crankAt(nonce)), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(HYDRA_EPHEMERAL_PROGRAM_ID), r(INSTRUCTIONS_SYSVAR)]),
  ], payer, [], quiet, er);
const cranks = await createAvoiding(takenCrank, schedule);
const [crankRefusal] = cranks.refusals;
check(
  "Schedule at the funded address is refused with AddressTaken before Hydra is asked",
  cranks.refusals.length === 1 && crankRefusal.error.code === ADDRESS_TAKEN && !crankRefusal.error.logs.some((line) => line.includes(`${HYDRA_EPHEMERAL_PROGRAM_ID} invoke`)),
  why(crankRefusal?.error ?? {}),
);
const crank = await crankAt(cranks.made);
const crankEr = await accountBytes(er, crank);
check("withFreshNonce dropped that nonce and Hydra made the crank at the next", crankEr?.owner === HYDRA_EPHEMERAL_PROGRAM_ID, `crank ${crank}, ${crankEr?.data.length} bytes`);
check("the book keeps the crank's address", (await readBook())?.crank === crank);
const ran = await until(async () => ((await readBook())?.ticks ?? 0n) >= 1n, 30_000);
check("the crank runs", !ran.timedOut, `first tick after ${ran.ms} ms`);
console.log(`      ${await squat(stranger, crank, "the crank's address, after it was made")}`);
const allRuns = await until(async () => ((await readBook())?.ticks ?? 0n) >= 4n, 30_000);
check("and keeps running after the stranger funded its address: all 4 runs", !allRuns.timedOut, `ticks ${(await readBook())?.ticks}`);

// 3. The permission of a delegated account: known once the book exists.
const permission = await pda(PERMISSION_PROGRAM_ID, ["permission:", addressBytes(book)]);
console.log(`      ${await squat(stranger, permission, "the book's permission address")}`);
const sealRefused = await send(o, er, "ER Seal over the stranger's lamports", [
  instruction(sealed, new Data(SEALED.SEAL), [w(book), w(permission), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(PERMISSION_PROGRAM_ID)]),
], payer, [], quiet, er).then(() => null, (error) => error);
check(
  "a delegated book's permission is still blocked (no nonce in its address): refused with AddressTaken",
  sealRefused?.code === ADDRESS_TAKEN,
  sealRefused ? why(sealRefused) : "it went through",
);

const failed = results.filter((x) => !x.pass);
console.log(`\n${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
