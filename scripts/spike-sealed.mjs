// Spike 2, the part that decides the design: can a program keep an account
// that no wallet can read, and still let any wallet's transaction change it?
//
// Runs `examples/sealed` (Init, Seal, PlaceBid) against a local private
// rollup: a local Solana validator, MagicBlock's rollup, and its query
// filtering service, the token-gated front door a private rollup is read
// through. Local is the default. Devnet is opt-in and never requests funds.
// See spike-sealed.md for the devnet budget and limits of this test.
//
//   node scripts/spike-sealed.mjs --devnet               # offline plan
//   node scripts/spike-sealed.mjs --devnet --probe       # public reads only
//   node scripts/spike-sealed.mjs --devnet --program <id> --keypair <devnet payer file> --send
//
//   SEALED_PROGRAM_ID=<id> cargo build-sbf --manifest-path examples/sealed/Cargo.toml --features bpf-entrypoint --sbf-out-dir <dir>
//   LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh "<id>=<dir>/sealed.so" -- node scripts/spike-sealed.mjs --program <id> --send
//
// What it cannot show: that the operator cannot read the account. Here the
// rollup's own port (7799) is open and is how the script checks results; on
// MagicBlock's private rollup that port is inside a TEE.
import { address, generateKeyPairSigner, getBase58Decoder, lamports } from "@solana/kit";
import {
  addressBytes,
  computeUnitLimit,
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
  rs,
  SYSTEM_PROGRAM_ID,
  w,
  ws,
} from "../dist/index.js";
import { accountBytes, banner, loadSigner, login as loginAt, options, rpcFor, send } from "./lib.mjs";

const PERMISSION_PROGRAM_ID = address("ACLseoPoyC3cBqoUtkbjZ4aDrkurZW86v19pXz2XQnp1");
const OP = { INIT: 0, SEAL: 1, PLACE_BID: 2, SCHEDULE: 3, CANCEL: 11 };
const INSTRUCTIONS_SYSVAR = address("Sysvar1nstructions1111111111111111111111111");
const CRANK_SEED = new TextEncoder().encode("sealed-tick-00000000000000000000");
const RUNS = 3n;
const INTERVAL = 40n;

import { PLACEHOLDER, setEndpoints, verifyDevnet } from "./private-spike.mjs";

const o = options({ program: process.env.SEALED_PROGRAM_ID });
const devnet = o.has("devnet");
const probe = o.has("probe");
const sealed = o.has("verify-sealed");
const resume = o.has("resume") || sealed;
if (sealed && (o.has("resume") || o.has("crank") || !devnet)) throw new Error("--verify-sealed needs devnet and skips Init, Schedule and Seal");
const crank = o.has("crank");
if (!devnet && (resume || crank)) throw new Error("--resume and --crank are devnet options");
setEndpoints(o, !resume);

banner(o, `rollup-kit spike 2: sealed account (${devnet ? "devnet TEE" : "local private rollup"})`);
const program = address(o.program);
const validator = address(o.validator);
const [l1, er] = [rpcFor(o.l1), rpcFor(o.er)];
const book = await pda(program, ["book"]);
const permission = await pda(PERMISSION_PROGRAM_ID, ["permission:", addressBytes(book)]);
const init = async (payer) => [
  ...(devnet ? [computeUnitLimit(400_000)] : []),
  instruction(program, new Data(OP.INIT).key(validator), [ws(payer), w(book), r(SYSTEM_PROGRAM_ID), ...(await delegationTail(book, program))]),
];
async function scheduleIx() {
  const nonce = newNonce();
  const key = await crankPda(book, crankSeed(CRANK_SEED, nonce));
  const accounts = [w(book), w(key), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(HYDRA_EPHEMERAL_PROGRAM_ID)];
  const schedule = instruction(program, new Data(OP.SCHEDULE).raw(nonce).u64(INTERVAL).u64(RUNS), [...accounts, r(INSTRUCTIONS_SYSVAR)]);
  return { key, schedule, cancel: instruction(program, new Data(OP.CANCEL), accounts) };
}
const seal = instruction(program, new Data(OP.SEAL), [w(book), w(permission), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(PERMISSION_PROGRAM_ID)]);
const placeBid = (bidder) => instruction(program, new Data(OP.PLACE_BID).u64(700), [rs(bidder), w(book)]);
console.log(`  program ${program}${program === PLACEHOLDER ? " (offline placeholder)" : ""}\n  book ${book}\n  permission ${permission}`);

if (devnet && (o.send || probe)) {
  await verifyDevnet(l1, er, validator);
  const read = async (rpc, key) => (await rpc.getAccountInfo(key, { encoding: "base64", commitment: "confirmed", dataSlice: { offset: 0, length: 0 } }).send()).value;
  if (!(await read(er, PERMISSION_PROGRAM_ID))?.executable) throw new Error("permission program unavailable on TEE");
  console.log(`Verified Solana devnet, TEE identity and permission program. Book rent ${await l1.getMinimumBalanceForRentExemption(136n).send()} lamports, plus 22400 sponsor lamports, delegation and fees.`);
  if (program !== PLACEHOLDER) {
    if (!(await read(l1, program))?.executable) throw new Error("deploy the sealed program on devnet first");
    const existing = await read(l1, book);
    if (await read(l1, permission)) throw new Error("permission address is occupied on Solana");
    if (resume ? existing?.owner !== DELEGATION_PROGRAM_ID : !!existing) {
      throw new Error(resume ? "resume needs a delegated book" : "fresh run needs an unused book address");
    }
    console.log(sealed ? "Checking a previously sealed book. The two sessions are new." : resume ? "Delegated book on Solana. Resume also requires an empty, unsealed book through both sessions." : "Executable program, unused book and permission addresses on devnet.");
  }
  if (probe) {
    console.log("Read-only probe complete. No private keys read, authentication or transactions.");
    process.exit(0);
  }
}

if (!o.send) {
  // Public stand-ins only. No key access, login, signing, or network calls.
  const standIn = (byte) => getBase58Decoder().decode(new Uint8Array(32).fill(byte));
  if (sealed) console.log("[dry-run] Verify an existing sealed book through two fresh sessions. No L1 signer.");
  else if (resume) console.log("[dry-run] Resume only after both sessions read an empty, unsealed book. No L1 signer.");
  else await send(o, l1, "L1 Init (delegates the book)", await init(standIn(1)));
  if (crank) {
    const { schedule, cancel } = await scheduleIx();
    await send(o, er, `ER Schedule Hydra (${RUNS} ticks every ${INTERVAL} slots)`, [schedule]);
    await send(o, er, "ER Cancel and verify the crank was cleared", [cancel]);
  }
  if (!sealed) await send(o, er, "ER Seal (private permission with no members)", [seal]);
  await send(o, er, "ER PlaceBid 700 by a fresh outsider", [placeBid(standIn(2))]);
  console.log("Dry run complete. Nothing was signed or sent.");
  process.exit(0);
}

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(check, timeoutMs = 30_000) {
  const started = Date.now();
  for (;;) {
    const value = await check().catch(() => null);
    if (value) return { value, ms: Date.now() - started };
    if (Date.now() - started > timeoutMs) return { value: null, ms: timeoutMs, timedOut: true };
    await wait(devnet ? 1_000 : 200);
  }
}
const results = [];
function check(name, pass, detail = "") {
  results.push({ check: name, pass: !!pass });
  console.log(`${pass ? "PASS" : "FAIL"}  ${name}${detail ? `  (${String(detail).slice(0, 220)})` : ""}`);
}

async function funded() {
  if (devnet) throw new Error("airdrops are local only");
  const signer = await generateKeyPairSigner();
  const signature = await l1.requestAirdrop(signer.address, lamports(5_000_000_000n)).send();
  await until(async () => (await l1.getSignatureStatuses([signature]).send()).value[0]?.confirmationStatus);
  return signer;
}

// Neither auth responses nor RPC URLs containing session tokens belong in logs.
const login = (signer) => loginAt(o.door, signer).catch(() => {
  throw new Error("TEE challenge or login failed");
});
const doorUrl = (token) => token ? `${o.door}/?token=${encodeURIComponent(token)}` : o.door;
/** Transport failures, malformed replies and rate limits are not privacy evidence. */
async function door(method, params, token) {
  const response = await fetch(doorUrl(token), {
    method: "POST",
    redirect: "error",
    signal: AbortSignal.timeout(15_000),
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
  });
  if (!token && [401, 403].includes(response.status)) return { denied: true };
  if (!response.ok) throw new Error(`${method} failed on the TEE (HTTP ${response.status})`);
  const body = await response.json();
  if (body?.error || body?.id !== 1 || !Object.hasOwn(body, "result")) throw new Error(`${method} failed on the TEE (RPC ${body?.error?.code ?? "malformed reply"})`);
  return body;
}
async function readThroughDoor(account, token) {
  const reply = await door("getAccountInfo", [account, { encoding: "base64", commitment: "confirmed" }], token);
  if (reply.denied) return { refused: "authentication required" };
  if (reply.result?.value === null) return { missing: true };
  const value = reply.result?.value;
  if (typeof value?.data?.[0] !== "string") throw new Error("malformed TEE account response");
  return { data: Buffer.from(value.data[0], "base64"), owner: value.owner };
}
const show = (read) => (read.data ? `${read.data.length} bytes returned` : read.missing ? "answered as if the account did not exist" : `refused: ${read.refused}`);

const u64 = (data, offset) => new DataView(data.buffer, data.byteOffset, data.byteLength).getBigUint64(offset, true);
// Book: bids @16, best @24, best_bidder @32.
const readBook = async (rpc) => {
  const { value } = await rpc.getAccountInfo(book, { encoding: "base64", commitment: "confirmed" }).send();
  if (!value) return null;
  const data = Buffer.from(value.data[0], "base64");
  if (data.length !== 136 || data.subarray(0, 8).toString() !== "SEALBOOK") return null;
  return { owner: value.owner, bids: u64(data, 16), best: u64(data, 24), bidder: getBase58Decoder().decode(data.slice(32, 64)),
    ticks: u64(data, 64), crank: getBase58Decoder().decode(data.slice(72, 104)) };
};

// The funded devnet key signs one Solana Init only. Both TEE identities
// are throwaways. Authenticate before creating an irreversible fixed PDA.
const payer = resume ? null : devnet ? await loadSigner(o.keypair) : await funded();
const sealer = devnet ? await generateKeyPairSigner() : payer;
const outsider = devnet ? await generateKeyPairSigner() : await funded();
const outsiderToken = await login(outsider);
const payerToken = await login(sealer);
check("two independent wallets get tokens by signing challenges", outsiderToken && payerToken && outsiderToken !== payerToken);
if (!results.at(-1).pass) throw new Error("independent TEE sessions required");
// Solana Kit can include the URL in an RPC error. Redact it at this
// command's error boundary, without changing the SDK's transport.
const redact = (err) => [outsiderToken, payerToken].reduce((text, token) =>
  text.replaceAll(token, "[redacted]").replaceAll(encodeURIComponent(token), "[redacted]"), String(err?.message ?? "Private RPC failure"));
process.on("uncaughtException", (err) => {
  console.error(redact(err));
  process.exit(1);
});
const [doorOutsider, doorPayer] = [rpcFor(doorUrl(outsiderToken)), rpcFor(doorUrl(payerToken))];
if (devnet) {
  const controls = await Promise.all([outsiderToken, payerToken].map((token) => readThroughDoor(program, token)));
  if (!controls.every((a) => a.data?.length)) throw new Error("deployed program is not visible through both authenticated sessions");
}
const visibleToBoth = async () => {
  const reads = await Promise.all([outsiderToken, payerToken].map((token) => readThroughDoor(book, token)));
  return reads.every((a) => a.owner === program && a.data?.length === 136 && a.data.subarray(0, 8).toString() === "SEALBOOK" && a.data.subarray(16, 64).every((b) => b === 0));
};
if (!resume) await send(o, l1, "L1 Init (delegates the book)", await init(payer.address), payer);
const delegated = await until(async () => (await readBook(l1))?.owner === DELEGATION_PROGRAM_ID, 60_000);
check("book is delegated on L1", !delegated.timedOut);
if (delegated.timedOut) throw new Error("delegation was not visible on Solana");
if (resume) {
  const base = await readBook(l1);
  if (base?.bids !== 0n || base.best !== 0n || base.bidder !== SYSTEM_PROGRAM_ID) throw new Error("resume requires a bid-free book on Solana");
  const permissions = await Promise.all([outsiderToken, payerToken].map((token) => readThroughDoor(permission, token)));
  if (!permissions.every((p) => p.missing)) throw new Error("resume refused: a permission already exists");
}
if (!sealed) {
  const cloned = await until(visibleToBoth, resume ? 10_000 : 60_000);
  check("before Seal both wallets read the empty program-owned book through the door", !cloned.timedOut);
  if (cloned.timedOut) throw new Error("TEE did not serve the delegated book to both wallets");
  console.log(`      before Seal, a read with no token: ${show(await readThroughDoor(book, null))}`);
}

// The crank must run while its book is still visible. Never cancel another
// crank. Only this run's fresh nonce authorizes the cleanup below.
async function testCrank() {
  const before = await readBook(doorPayer);
  if (before?.crank !== SYSTEM_PROGRAM_ID) throw new Error("book unavailable or already has a crank");
  const { key, schedule, cancel } = await scheduleIx();
  try {
    await send(o, doorPayer, `ER Schedule Hydra (${RUNS} ticks every ${INTERVAL} slots)`, [schedule], sealer);
    const account = await accountBytes(doorPayer, key);
    check("Hydra owns the scheduled crank", account?.owner === HYDRA_EPHEMERAL_PROGRAM_ID);
    check("the book records the new crank", (await readBook(doorPayer))?.crank === key);
    const fired = await until(async () => {
      const state = await readBook(doorPayer);
      return state?.crank === key && state.ticks >= before.ticks + RUNS ? state : null;
    }, 45_000);
    check("the crank ran three unattended ticks", fired.value?.ticks === before.ticks + RUNS, `${fired.ms} ms`);
    if (fired.value) {
      await wait(3_000);
      check("the finite crank stopped after three ticks", (await readBook(doorPayer))?.ticks === before.ticks + RUNS);
    }
  } finally {
    const current = await readBook(doorPayer);
    if (current?.crank === key) {
      await send(o, doorPayer, "ER Cancel (clear the finite crank)", [cancel], sealer);
      check("cancel cleared the book and crank account", (await readBook(doorPayer))?.crank === SYSTEM_PROGRAM_ID &&
        (await accountBytes(doorPayer, key)) === null);
    } else {
      check("book no longer names this crank", current?.crank === SYSTEM_PROGRAM_ID);
    }
  }
}
if (crank) {
  try {
    await testCrank();
  } catch (error) {
    check("Hydra rehearsal", false, redact(error));
  }
  if (!await visibleToBoth()) throw new Error("could not verify both wallets still read an empty book before Seal");
}

// A failed crank must fail the final report without suppressing privacy checks.
const privacyStart = results.length;
if (!sealed) await send(o, doorPayer, "ER Seal (through the door)", [seal], sealer);
const permissionEr = await accountBytes(devnet ? doorPayer : er, permission);
const validPermission = permissionEr?.owner === PERMISSION_PROGRAM_ID && permissionEr.data.length === 68 &&
  permissionEr.data[34] === 1 && addressBytes(book).every((byte, i) => permissionEr.data[2 + i] === byte);
if (devnet && !permissionEr) {
  // The TEE filters permission accounts too. Verify the observable behavior
  // below. Only the unfiltered local validator can prove the member count.
  const reads = await Promise.all([outsiderToken, payerToken].map((token) => readThroughDoor(permission, token)));
  if (!reads.every((p) => p.missing)) throw new Error("inconsistent permission visibility");
  console.log("SKIP  TEE filtered the permission record. Its member count cannot be inspected.");
} else {
  check("a private permission for this book has only its default member", validPermission);
  if (!validPermission) throw new Error("private permission was not verified");
}
check("the permission does not exist on L1", (await accountBytes(l1, permission)) === null);

const asOutsider = await readThroughDoor(book, outsiderToken);
check("an outsider cannot read the sealed book", !asOutsider.data, show(asOutsider));
const asPayer = await readThroughDoor(book, payerToken);
check(sealed ? "a second fresh wallet cannot read the book" : "the wallet that sealed it cannot read it either", !asPayer.data, show(asPayer));
const noToken = await readThroughDoor(book, null);
check("a read with no token gets nothing", !noToken.data, show(noToken));

if (results.slice(privacyStart).some((item) => !item.pass)) throw new Error("book privacy failed before bidding");
const bid = await send(o, doorOutsider, "ER PlaceBid 700 by the outsider (through the door)", [placeBid(outsider.address)], outsider);
if (devnet) {
  // No privileged read on the TEE. Successful execution of this example's
  // PlaceBid implies the program incremented bids, but cannot expose its value.
  const { value: [status] } = await doorOutsider.getSignatureStatuses([bid.signature]).send();
  check("the TEE confirmed the outsider's PlaceBid without an execution error", status?.err === null && ["confirmed", "finalized"].includes(status.confirmationStatus));
  console.log("      The TEE has no operator read port. Exact post-bid contents cannot be independently checked.");
} else {
  const after = await readBook(er);
  check("the outsider's transaction changed the sealed book", after?.bids === 1n && after?.best === 700n && after?.bidder === outsider.address, `bids ${after?.bids}, best ${after?.best}`);
}
const afterDoor = await readThroughDoor(book, outsiderToken);
check("and the outsider still cannot read it", !afterDoor.data, show(afterDoor));
if (devnet) {
  for (const token of [outsiderToken, payerToken]) {
    const control = await readThroughDoor(program, token);
    if (!control.data?.length) throw new Error("public control lost after bidding");
  }
  check("the second wallet cannot read the book after the bid", (await readThroughDoor(book, payerToken)).missing);
}

// The bid amount is in the transaction's data, so the transaction must be
// as unreadable to other wallets as the account is.
const transaction = (token) => door("getTransaction", [bid.signature, { encoding: "json", maxSupportedTransactionVersion: 0 }], token);
// What a returned transaction gives away: the bid is the 8 bytes after the opcode.
const bidData = getBase58Decoder().decode(new Data(OP.PLACE_BID).u64(700).done());
function exposure(answer) {
  const tx = answer.result;
  if (answer.denied || tx === null) return { amount: false, text: answer.denied ? "authentication required" : "nothing returned" };
  if (!tx?.transaction?.message || !Array.isArray(tx.transaction.message.instructions)) throw new Error("malformed getTransaction result");
  const instructions = tx.transaction.message.instructions;
  const amount = instructions.some((ix) => ix.data === bidData);
  const keys = tx.transaction?.message?.accountKeys ?? [];
  return {
    amount,
    text: `${instructions.length} instructions (bid amount ${amount ? "readable" : "not present"}), ${keys.length} account keys${keys.includes(book) ? " incl. the book" : ""}, ${(tx.meta?.logMessages ?? []).length} log lines, ${(tx.meta?.postBalances ?? []).length} balances`,
  };
}
const own = exposure(await transaction(outsiderToken));
console.log(`      the bidder reading their own transaction: ${own.text}`);
const other = exposure(await transaction(payerToken));
check("another wallet cannot read the bid amount from the transaction", !other.amount, other.text);
const anonymous = exposure(await transaction(null));
check("nor can a caller with no token", !anonymous.amount, anonymous.text);
const history = await door("getSignaturesForAddress", [book], payerToken);
if (!Array.isArray(history.result)) throw new Error("invalid history response");
check("another wallet cannot list the book's transactions", !history.result.length, `${history.result.length} signatures`);
const bidderHistory = await door("getSignaturesForAddress", [outsider.address], payerToken);
console.log(`      another wallet listing the bidder's transactions: ${bidderHistory.result ? `${bidderHistory.result.length} signatures` : JSON.stringify(bidderHistory.error ?? null)}`);

await wait(3000);
const base = await readBook(l1);
check("the final L1 read still has no bid", base?.owner === DELEGATION_PROGRAM_ID && base.bids === 0n && base.best === 0n && base.bidder === SYSTEM_PROGRAM_ID);

const failed = results.filter((x) => !x.pass);
console.log(`\n${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
