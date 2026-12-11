// Spike 4: can a stranger block an account the rollup has not made yet by
// sending lamports to its address on Solana? Three kinds, at the fixed
// addresses the examples used before round 5:
//
// * an ephemeral account: the counter's board, `["board"]`;
// * a Hydra crank: the sealed example's, `["crank", book, "sealed-tick-…"]`
//   under Hydra;
// * a permission: the sealed book's, `["permission:", book]` under the
//   permission program.
//
// Local only: fresh keys and local airdrops.
//
//   scripts/local-rollup.sh "<counter id>=<dir>/counter.so@<authority.json>" "<sealed id>=<dir>/sealed.so" -- \
//     node scripts/spike-squat.mjs --counter <counter id> --sealed <sealed id> --authority <authority.json> --send
import { address, generateKeyPairSigner, lamports } from "@solana/kit";
import {
  addressBytes,
  Data,
  delegationTail,
  instruction,
  MAGIC_PROGRAM_ID,
  MAGIC_VAULT_ID,
  pda,
  programDataPda,
  r,
  SYSTEM_PROGRAM_ID,
  transferInstruction,
  w,
  ws,
} from "../dist/index.js";
import { accountBytes, banner, loadSigner, options, rpcFor, send } from "./lib.mjs";

const HYDRA_EPHEMERAL_PROGRAM_ID = address("eHyd5BU8QffvHi4GnXwxrK4WpS7pM2x9UGKHBWii7mf");
const PERMISSION_PROGRAM_ID = address("ACLseoPoyC3cBqoUtkbjZ4aDrkurZW86v19pXz2XQnp1");
const INSTRUCTIONS_SYSVAR = address("Sysvar1nstructions1111111111111111111111111");
const CRANK_SEED = new TextEncoder().encode("sealed-tick-00000000000000000000");
const COUNTER = { INIT: 0, INIT_BOARD: 2 };
const SEALED = { INIT: 0, SEAL: 1, SCHEDULE: 3 };
/** What the stranger sends: about the cost of the attack. */
const SQUAT = 1_000_000n;

const o = options({ counter: process.env.COUNTER_PROGRAM_ID, sealed: process.env.SEALED_PROGRAM_ID, authority: undefined });
o.l1 = o.get("l1") ?? "http://127.0.0.1:8899";
o.er = o.get("er") ?? "http://127.0.0.1:7799";
o.validator ??= "mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev";
banner(o, "rollup-kit spike 4: addresses a stranger can block (local rollup)");
if (!o.counter || !o.sealed || !o.authority) throw new Error("--counter <id> --sealed <id> --authority <the counter's upgrade authority keypair>");
if (!/127\.0\.0\.1|localhost/.test(o.l1 + o.er)) throw new Error("this spike only runs against local validators");
if (!o.send) {
  console.log("needs --send: it only ever talks to the local validators above");
  process.exit(0);
}

const [counter, sealed, validator] = [address(o.counter), address(o.sealed), address(o.validator)];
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
  console.log(`${pass ? "PASS" : "FAIL"}  ${name}${detail ? `  (${String(detail).slice(0, 300)})` : ""}`);
}
async function airdrop(signer, amount = 5_000_000_000n) {
  const signature = await l1.requestAirdrop(signer.address, lamports(amount)).send();
  await until(async () => (await l1.getSignatureStatuses([signature]).send()).value[0]?.confirmationStatus === "confirmed");
  return signer;
}
/** The refusal (its first line and the Magic or Hydra program's failure), or null when it went through. */
async function refused(label, rpc, instructions, payer) {
  try {
    await send(o, rpc, label, instructions, payer, [], quiet, er);
    return null;
  } catch (error) {
    const why = (error.logs ?? []).filter((line) => /failed|invalid|already/i.test(line)).slice(-2).join(" | ");
    return `${String(error.message).split("\n")[0]}${why ? ` | ${why}` : ""}`;
  }
}
/** A stranger sends `SQUAT` lamports to `target` on Solana; returns how the rollup then shows the address. */
async function squat(stranger, target, what) {
  await send(o, l1, `L1 a stranger sends ${SQUAT} lamports to ${what}`, [transferInstruction(stranger.address, target, SQUAT)], stranger, [], quiet);
  const seen = await accountBytes(er, target);
  check(`the rollup shows ${what} as a system account holding the stranger's lamports`, seen?.owner === SYSTEM_PROGRAM_ID && seen.lamports === SQUAT, seen ? `owner ${seen.owner}, ${seen.lamports} lamports, ${seen.data.length} bytes` : "nothing there");
}

const stranger = await airdrop(await generateKeyPairSigner());

// 1. An ephemeral account: the counter's board at ["board"].
const me = await airdrop(await loadSigner(o.authority), 10_000_000_000n);
const [config, sponsor, board] = await Promise.all([pda(counter, ["config"]), pda(counter, ["sponsor"]), pda(counter, ["board"])]);
await send(o, l1, "L1 counter Init (delegates the sponsor)", [
  instruction(counter, new Data(COUNTER.INIT).key(validator).key(me.address), [
    ws(me.address), w(config), w(sponsor), r(SYSTEM_PROGRAM_ID), r(await programDataPda(counter)), ...(await delegationTail(sponsor, counter)),
  ]),
], me, [], quiet);
check("the rollup holds the counter's sponsor", !(await until(async () => (await accountBytes(er, sponsor))?.owner === counter)).timedOut);
await squat(stranger, board, "the board's address");
const boardRefused = await refused("ER InitBoard over the stranger's lamports", er, [
  instruction(counter, new Data(COUNTER.INIT_BOARD), [ws(me.address), r(config), w(sponsor), w(board), r(SYSTEM_PROGRAM_ID), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID)]),
], me);
check("InitBoard is refused: the Magic program will not make an ephemeral account there", /invalid account data/i.test(boardRefused ?? ""), boardRefused ?? "it went through");

// 2 and 3. A Hydra crank and a permission of the sealed example's book.
const payer = await airdrop(await generateKeyPairSigner());
const book = await pda(sealed, ["book"]);
const crank = await pda(HYDRA_EPHEMERAL_PROGRAM_ID, ["crank", addressBytes(book), CRANK_SEED]);
const permission = await pda(PERMISSION_PROGRAM_ID, ["permission:", addressBytes(book)]);
await send(o, l1, "L1 sealed Init (delegates the book)", [
  instruction(sealed, new Data(SEALED.INIT).key(validator), [ws(payer.address), w(book), r(SYSTEM_PROGRAM_ID), ...(await delegationTail(book, sealed))]),
], payer, [], quiet);
check("the rollup holds the book", !(await until(async () => (await accountBytes(er, book))?.owner === sealed)).timedOut);
await squat(stranger, crank, "the crank's address");
const crankRefused = await refused("ER Schedule over the stranger's lamports", er, [
  instruction(sealed, new Data(SEALED.SCHEDULE).u64(20).u64(5), [w(book), w(crank), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(HYDRA_EPHEMERAL_PROGRAM_ID), r(INSTRUCTIONS_SYSVAR)]),
], payer);
check("Schedule is refused: no crank can be made there", crankRefused !== null, crankRefused ?? "it went through");
await squat(stranger, permission, "the book's permission address");
const sealRefused = await refused("ER Seal over the stranger's lamports", er, [
  instruction(sealed, new Data(SEALED.SEAL), [w(book), w(permission), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(PERMISSION_PROGRAM_ID)]),
], payer);
check("Seal is refused: the book can never be sealed", sealRefused !== null, sealRefused ?? "it went through");

const failed = results.filter((x) => !x.pass);
console.log(`\n${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
