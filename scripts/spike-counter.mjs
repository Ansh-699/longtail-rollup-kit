// Spike 1: the counter example against a real MagicBlock rollup. It checks
// what the LiteSVM mocks cannot: that delegation, an ephemeral account, a
// commit with its post-commit action, and commit-and-undelegate behave on a
// live rollup the way the kit assumes.
//
// Local (fresh keys, local airdrop; nothing leaves this machine). Init
// requires the program's upgrade authority, so the program is loaded as an
// upgradeable program whose authority is a throwaway keypair the script
// signs with:
//
//   COUNTER_PROGRAM_ID=<id> cargo build-sbf ... --sbf-out-dir target/e2e   # id of a throwaway keypair
//   scripts/local-rollup.sh "<id>=target/e2e/counter.so@<authority.json>" -- \
//     node scripts/spike-counter.mjs --program <id> --l1 localnet --er er-local --authority <authority.json> --send
//
// Devnet (spends SOL from --keypair, which must be the program's upgrade
// authority, who becomes admin; the program must already be deployed and
// not yet initialised):
//
//   node scripts/spike-counter.mjs --program <id> --validator <rollup validator> --keypair <file> --send
//
// After a successful devnet run, --retry-action reuses that funded sponsor.
// It directs one Record to a missing test tally and retries on the real one.
//
// Without --send it prints the plan and sends nothing. Exit code 1 if any
// check fails.
import { writeFileSync } from "node:fs";
import { address, generateKeyPairSigner, lamports } from "@solana/kit";
import {
  commitTail,
  Data,
  DELEGATION_PROGRAM_ID,
  delegationTail,
  instruction,
  MAGIC_PROGRAM_ID,
  MAGIC_VAULT_ID,
  newNonce,
  pda,
  addressBytes,
  programDataPda,
  r,
  rs,
  SYSTEM_PROGRAM_ID,
  topUp,
  topUpRentPoolPda,
  transferInstruction,
  w,
  ws,
} from "../dist/index.js";
import { accountBytes, banner, devnetOnly, fetchTx, loadSigner, options, rpcFor, send } from "./lib.mjs";

const LOCAL_VALIDATOR = "mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev";
const OP = { INIT: 0, OPEN: 1, INIT_BOARD: 2, POST_REFERENCE: 3, BUMP: 4, SETTLE: 5, RECORD: 6, CHECKPOINT: 7, RELEASE: 8, CLOSE: 9, CLOSE_BOARD: 12 };

const o = options({ program: process.env.COUNTER_PROGRAM_ID, out: "", float: "10000000", authority: undefined });
const retry = o.has("retry-action");
const local = [o.l1, o.er].every((url) => ["127.0.0.1", "localhost", "[::1]"].includes(new URL(url).hostname));
if (local && retry) throw new Error("--retry-action needs the funded devnet example");
if (local) o.validator ??= LOCAL_VALIDATOR;
banner(o, "rollup-kit spike 1: counter");
if (!o.program) throw new Error("--program <counter program id> (or COUNTER_PROGRAM_ID)");
if (!o.validator) throw new Error("--validator <rollup validator identity> is required outside local validators");

const program = address(o.program);
const validator = address(o.validator);
const [l1, er] = [rpcFor(o.l1), rpcFor(o.er)];

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(what, check, timeoutMs = 60_000) {
  const started = Date.now();
  for (;;) {
    const value = await check().catch(() => null);
    if (value) return { value, ms: Date.now() - started };
    if (Date.now() - started > timeoutMs) return { value: null, ms: timeoutMs, timedOut: what };
    await wait(200);
  }
}

const results = [];
function check(name, pass, detail = "") {
  results.push({ check: name, pass: !!pass, detail: String(detail) });
  console.log(`${pass ? "PASS" : "FAIL"}  ${name}${detail ? `  (${detail})` : ""}`);
  return !!pass;
}
const steps = [];
async function step(name, rpc, instructions, payer) {
  const where = rpc === l1 ? "L1" : "ER";
  const sent = await send(o, rpc, `${where} ${name}`, instructions, payer);
  if (sent) steps.push({ step: name, where, ...sent });
  return sent;
}

// One wallet plays admin, reporter and counter owner.
let me;
if (!o.send) {
  me = await generateKeyPairSigner();
  console.log("(dry run: instructions are built for a placeholder wallet)");
} else if (local) {
  if (!o.authority) throw new Error("--authority <keypair file>: the upgrade authority the program was loaded with (<id>=<so>@<file>)");
  me = await loadSigner(o.authority);
  const signature = await l1.requestAirdrop(me.address, lamports(10_000_000_000n)).send();
  await until("the airdrop", async () => (await l1.getSignatureStatuses([signature]).send()).value[0]?.confirmationStatus);
} else {
  await devnetOnly(o, l1);
  if ((await er.getIdentity().send()).identity !== validator) throw new Error("unexpected rollup validator");
  me = await loadSigner(o.keypair);
}

const config = await pda(program, ["config"]);
const programData = await programDataPda(program);
const sponsor = await pda(program, ["sponsor"]);
// The board's address ends with a nonce picked when it is made, which the
// sponsor keeps; until then there is no board to name.
let boardNonce = newNonce();
let board = await pda(program, ["board", boardNonce]);
const counter = await pda(program, ["counter", addressBytes(me.address)]);
const tally = await pda(program, ["tally", addressBytes(me.address)]);
const commit = await commitTail(validator);
const destination = retry ? await pda(program, ["missing-test-tally", addressBytes(me.address), boardNonce]) : tally;

const ix = {
  init: async (admin = me.address) =>
    instruction(program, new Data(OP.INIT).key(validator).key(me.address), [
      ws(admin), w(config), w(sponsor), r(SYSTEM_PROGRAM_ID), r(programData), ...(await delegationTail(sponsor, program)),
    ]),
  open: async () =>
    instruction(program, new Data(OP.OPEN), [
      ws(me.address), r(config), w(counter), w(tally), r(SYSTEM_PROGRAM_ID), ...(await delegationTail(counter, program)),
    ]),
  initBoard: () =>
    instruction(program, new Data(OP.INIT_BOARD).raw(boardNonce), [
      ws(me.address), r(config), w(sponsor), w(board), r(SYSTEM_PROGRAM_ID), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID),
    ]),
  postReference: (value, publishTime) =>
    instruction(program, new Data(OP.POST_REFERENCE).i64(value).u64(0).i64(publishTime), [rs(me.address), r(config), r(sponsor), w(board)]),
  bump: (amount) => instruction(program, new Data(OP.BUMP).u64(amount), [rs(me.address), w(counter), r(sponsor), r(board)]),
  settle: () => instruction(program, new Data(OP.SETTLE), [rs(me.address), r(config), w(counter), w(sponsor), r(destination), ...commit]),
  checkpoint: () => instruction(program, new Data(OP.CHECKPOINT), [rs(me.address), r(config), w(counter), w(sponsor), ...commit]),
  record: () => instruction(program, new Data(OP.RECORD), [r(counter), w(tally)]),
  release: () => instruction(program, new Data(OP.RELEASE), [rs(me.address), r(config), w(counter), w(sponsor), ...commit]),
  close: () => instruction(program, new Data(OP.CLOSE), [ws(me.address), w(counter), w(tally)]),
  closeBoard: () =>
    instruction(program, new Data(OP.CLOSE_BOARD), [ws(me.address), r(config), w(sponsor), w(board), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID)]),
};

const u64 = (data, offset) => new DataView(data.buffer, data.byteOffset, data.byteLength).getBigUint64(offset, true);
// Counter: count @48, settled @56. Tally: recorded @48, records @56.
const readCounter = async (rpc) => {
  const a = await accountBytes(rpc, counter);
  return a && a.data.length >= 72 ? { owner: a.owner, count: u64(a.data, 48), settled: u64(a.data, 56) } : null;
};
const readTally = async () => {
  const a = await accountBytes(l1, tally);
  return a && a.data.length >= 64 ? { owner: a.owner, recorded: u64(a.data, 48), records: u64(a.data, 56) } : null;
};
const lamportsOf = async (rpc, account) => (await accountBytes(rpc, account))?.lamports ?? null;
// Sponsor: commits @16, the board's nonce @24..32.
const sponsorCommits = async (rpc) => {
  const a = await accountBytes(rpc, sponsor);
  return a && a.data.length >= 24 ? u64(a.data, 16) : null;
};
const sponsorBoardNonce = async (rpc) => (await accountBytes(rpc, sponsor))?.data.slice(24, 32);

if (!o.send) {
  if (!retry) await step("Init (delegates the sponsor)", l1, [await ix.init()], me);
  await step("Open (delegates the counter)", l1, [await ix.open()], me);
  await step("InitBoard (ephemeral)", er, [ix.initBoard()], me);
  await step("PostReference + Bump 3", er, [ix.postReference(1_000_000, 0), ix.bump(3)], me);
  if (!retry) await step("TopUp the sponsor", l1, [await topUp(me.address, sponsor, BigInt(o.float))], me);
  await step(retry ? "Settle with a missing test tally" : "Settle (commit + Record action)", er, [ix.settle()], me);
  if (retry) await step("Retry Record twice in one transaction", l1, [ix.record(), ix.record()], me);
  await step("Release (commit + undelegate)", er, [ix.release()], me);
  await step("Close", l1, [ix.close()], me);
  await step("CloseBoard", er, [ix.closeBoard()], me);
  process.exit(0);
}

if (retry) {
  const cfg = await accountBytes(l1, config);
  const matches = (offset, key) => addressBytes(key).every((byte, i) => cfg.data[offset + i] === byte);
  if (cfg?.owner !== program || cfg.data.length !== 112 || !matches(16, me.address) || !matches(48, me.address) || !matches(80, validator)) {
    throw new Error("retry requires the initialized example's admin, reporter and validator");
  }
  if (await accountBytes(l1, counter) || await accountBytes(l1, tally) || await accountBytes(l1, destination)) throw new Error("test addresses are in use");
  const current = await accountBytes(er, sponsor);
  if (current?.owner !== program || current.lamports < 1_000_000n || current.data.slice(24, 32).some(Boolean)) throw new Error("expected an idle, funded sponsor");
} else if (await accountBytes(l1, config)) throw new Error(`the program at ${program} is already initialised; this spike wants a fresh deployment`);

// 0. Only the upgrade authority inits a fresh deploy.
if (local) {
  const squatter = await generateKeyPairSigner();
  const airdrop = await l1.requestAirdrop(squatter.address, lamports(1_000_000_000n)).send();
  await until("the squatter's airdrop", async () => (await l1.getSignatureStatuses([airdrop]).send()).value[0]?.confirmationStatus === "confirmed");
  const squatted = await step("Init by a wallet that is not the upgrade authority", l1, [await ix.init(squatter.address)], squatter).then(
    () => null,
    (error) => String(error.message).split("\n")[0],
  );
  check("Init by anyone but the upgrade authority is refused (Unauthorized, 0x6b04)", /"Custom":"?27396/.test(squatted ?? ""), squatted ?? "it was accepted");
}

// 1. Delegation on create.
if (!retry) await step("Init (delegates the sponsor)", l1, [await ix.init()], me);
check("sponsor is delegated on L1", (await accountBytes(l1, sponsor))?.owner === DELEGATION_PROGRAM_ID);
await step("Open (delegates the counter)", l1, [await ix.open()], me);
check("counter is delegated on L1", (await readCounter(l1))?.owner === DELEGATION_PROGRAM_ID);
check("tally stays with the program on L1", (await readTally())?.owner === program);

// 2. The rollup clones delegated accounts on first use.
const cloned = await until("the counter in the rollup", async () => (await readCounter(er))?.owner === program);
check("rollup sees the delegated counter as the program's", !cloned.timedOut, `${cloned.ms} ms`);

// 3. An ephemeral account: rollup only, rent from the delegated sponsor.
const sponsorBefore = await lamportsOf(er, sponsor);
await step("InitBoard (ephemeral)", er, [ix.initBoard()], me);
const boardEr = await accountBytes(er, board);
check("board exists in the rollup, owned by the program", boardEr?.owner === program, `${boardEr?.data.length} bytes`);
check("board does not exist on L1", (await accountBytes(l1, board)) === null);
const kept = await sponsorBoardNonce(er);
check("the sponsor keeps the board's nonce, and the board is found from it", kept && (await pda(program, ["board", kept])) === board, kept ? Buffer.from(kept).toString("hex") : "no nonce");
const sponsorAfterBoard = await lamportsOf(er, sponsor);
console.log(`      sponsor paid ${sponsorBefore - sponsorAfterBoard} lamports of ephemeral rent (kit formula: (48 + 60) * 32 = 3456)`);

// 4. Rollup writes stay in the rollup until a commit.
await step("PostReference + Bump 3", er, [ix.postReference(1_000_000, Math.floor(Date.now() / 1000) - 1), ix.bump(3)], me);
check("count is 3 in the rollup", (await readCounter(er))?.count === 3n);
await wait(3000);
check("L1 copy still shows 0 three seconds later (no commit yet)", (await readCounter(l1))?.count === 0n);

if (!retry) {
  // 5. The sponsor pays for commits out of what it holds above its rent, so
  // straight after Init (rent only) a commit is refused, and a refused
  // commit changes nothing.
  const refused = await step("Settle with an unfunded sponsor", er, [ix.settle()], me).then(
    () => null,
    (error) => String(error.message).split("\n")[0],
  );
  check("commit is refused while the sponsor holds only rent", /InsufficientFundsForRent/.test(refused ?? ""), refused ?? "it was accepted");
  check("the refused commit left the counter unsettled", (await readCounter(er))?.settled === 0n);

  const float = BigInt(o.float);
  const sponsorUnfunded = await lamportsOf(er, sponsor);
  if (local) {
    // The ephemeral SPL program pays the rent of its one-shot transfer
    // accounts from a shared pool, which a fresh local validator starts empty.
    await step("Fund the local rent pool", l1, [transferInstruction(me.address, await topUpRentPoolPda(), 50_000_000)], me);
  }
  await step("TopUp the sponsor", l1, [await topUp(me.address, sponsor, float)], me);
  const funded = await until("the top-up in the rollup", async () => (await lamportsOf(er, sponsor)) >= sponsorUnfunded + float);
  check("top-up from L1 reaches the delegated sponsor in the rollup", !funded.timedOut, `${float} lamports in ${funded.ms} ms`);

  // 6. One intent, two accounts: Checkpoint commits the counter and the
  // sponsor itself (the fee payer) together.
  await step("Checkpoint (one intent: the counter and the sponsor)", er, [ix.checkpoint()], me);
  const checkpointed = await until("both on L1", async () => (await readCounter(l1))?.count === 3n && (await sponsorCommits(l1)) === 1n);
  check("one commit intent carried both accounts to L1 (counter count 3, sponsor commits 1)", !checkpointed.timedOut, `${checkpointed.ms} ms`);
}

// 7. Commit with a post-commit action.
const sponsorBeforeCommit = await lamportsOf(er, sponsor);
await step(retry ? "Settle with a missing test tally" : "Settle (commit + Record action)", er, [ix.settle()], me);
const committed = await until("the commit on L1", async () => (await readCounter(l1))?.settled === 3n);
check("commit landed on L1 (settled = 3)", !committed.timedOut, `${committed.ms} ms`);
if (retry) {
  // A missing destination should affect only Record. Look for a failed L1
  // transaction separately. Some committers suppress a failed simulation.
  const failedAction = await until("failed action", async () => {
    const history = await l1.getSignaturesForAddress(destination, { limit: 5, commitment: "confirmed" }).send();
    return history.find((entry) => entry.err);
  }, 12_000);
  check("the failed Record transaction is visible on Solana", !!failedAction.value);
  console.log(failedAction.value ? `      failed action on Solana: ${failedAction.value.signature}` : "      no failed action signature visible on Solana");
  if (failedAction.value) steps.push({ step: "Failed Record", where: "L1", signature: failedAction.value.signature });
  check("the commit survived without updating the tally", !committed.timedOut && (await readTally())?.records === 0n);
  if (committed.timedOut) throw new Error("no committed outcome to retry");
  await step("Retry Record twice in one transaction", l1, [ix.record(), ix.record()], me);
  const after = await readTally();
  check("both retries together recorded exactly one outcome", after?.recorded === 3n && after.records === 1n);
} else {
  const recorded = await until("the Record action on L1", async () => (await readTally())?.recorded === 3n, 30_000);
  check("post-commit action ran on L1 (tally.recorded = 3)", !recorded.timedOut, `${recorded.ms} ms after the commit was seen`);
  if (recorded.timedOut) {
    // The documented behaviour: a dropped action does not undo the commit, and anyone may retry it.
    await step("Record by hand (the retry path)", l1, [ix.record()], me);
    check("manual Record after a dropped action works", (await readTally())?.recorded === 3n);
  }
  check("the action ran exactly once", (await readTally())?.records === 1n, `records = ${(await readTally())?.records}`);
  // The commit and its action reach Solana in the committor's own
  // transactions, which are version 1: `fetchTx` must still read them.
  const committed_on_l1 = (await l1.getSignaturesForAddress(tally, { limit: 5 }).send()).filter((entry) => !entry.err);
  const committorTx = committed_on_l1.length ? await fetchTx(l1, committed_on_l1[0].signature) : null;
  check("the committor's transaction on Solana can be read", committorTx?.meta, `version ${committorTx?.version}, ${committorTx?.meta?.logMessages?.length ?? 0} log lines`);
  const asV0 = committed_on_l1.length
    ? await l1.getTransaction(committed_on_l1[0].signature, { encoding: "json", maxSupportedTransactionVersion: 0, commitment: "confirmed" }).send().then(() => "returned", (error) => String(error.message).split("\n")[0])
    : "no transaction";
  console.log(`      asked for version 0 only, the RPC answers: ${asV0}`);
}
console.log(`      commit cost the sponsor ${sponsorBeforeCommit - (await lamportsOf(er, sponsor))} lamports in the rollup`);

// 8. Commit and undelegate, then close on L1.
const sponsorBeforeRelease = await lamportsOf(er, sponsor);
await step("Release (commit + undelegate)", er, [ix.release()], me);
const released = await until("the counter back on L1", async () => (await readCounter(l1))?.owner === program);
check("counter is the program's again on L1", !released.timedOut, `${released.ms} ms`);
console.log(`      commit and undelegate cost the sponsor ${sponsorBeforeRelease - (await lamportsOf(er, sponsor))} lamports in the rollup`);
await step("Close", l1, [ix.close()], me);
check("counter and tally are closed on L1", (await accountBytes(l1, counter)) === null && (await accountBytes(l1, tally)) === null);

// 9. Closing the ephemeral account refunds the sponsor.
const sponsorBeforeClose = await lamportsOf(er, sponsor);
await step("CloseBoard", er, [ix.closeBoard()], me);
check("board is gone from the rollup", (await accountBytes(er, board)) === null);
console.log(`      closing the board returned ${(await lamportsOf(er, sponsor)) - sponsorBeforeClose} lamports to the sponsor`);

const failed = results.filter((x) => !x.pass);
if (o.out) writeFileSync(o.out, JSON.stringify({ l1: new URL(o.l1).origin, er: new URL(o.er).origin, program, validator, steps, results }, null, 2));
console.log(`\n${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
