// Spike 2, the part that decides the design: can a program keep an account
// that no wallet can read, and still let any wallet's transaction change it?
//
// Runs `examples/sealed` (Init, Seal, PlaceBid) against a local private
// rollup: a local Solana validator, MagicBlock's rollup, and its query
// filtering service, the token-gated front door a private rollup is read
// through. Local only: fresh keys and local airdrops.
//
//   SEALED_PROGRAM_ID=<id> cargo build-sbf --manifest-path examples/sealed/Cargo.toml --features bpf-entrypoint --sbf-out-dir <dir>
//   LOCAL_ROLLUP_PRIVATE=1 scripts/local-rollup.sh "<id>=<dir>/sealed.so" -- node scripts/spike-sealed.mjs --program <id> --send
//
// What it cannot show: that the operator cannot read the account. Here the
// rollup's own port (7799) is open and is how the script checks results; on
// MagicBlock's private rollup that port is inside a TEE.
import { address, generateKeyPairSigner, getBase58Decoder, getUtf8Encoder, lamports, signBytes } from "@solana/kit";
import {
  addressBytes,
  Data,
  DELEGATION_PROGRAM_ID,
  delegationTail,
  instruction,
  MAGIC_PROGRAM_ID,
  MAGIC_VAULT_ID,
  pda,
  r,
  rs,
  SYSTEM_PROGRAM_ID,
  w,
  ws,
} from "../dist/index.js";
import { accountBytes, banner, options, rpcFor, send } from "./lib.mjs";

const PERMISSION_PROGRAM_ID = address("ACLseoPoyC3cBqoUtkbjZ4aDrkurZW86v19pXz2XQnp1");
const OP = { INIT: 0, SEAL: 1, PLACE_BID: 2 };

const o = options({ program: process.env.SEALED_PROGRAM_ID, door: "http://127.0.0.1:6699" });
o.l1 = o.get("l1") ?? "http://127.0.0.1:8899";
o.er = o.get("er") ?? "http://127.0.0.1:7799";
o.validator ??= "mAGicPQYBMvcYveUZA5F5UNNwyHvfYh5xkLS2Fr1mev";
banner(o, "rollup-kit spike 2: sealed account (local private rollup)");
if (!o.program) throw new Error("--program <sealed program id> (or SEALED_PROGRAM_ID)");
if (!/127\.0\.0\.1|localhost/.test(o.l1 + o.er + o.door)) throw new Error("this spike only runs against local validators");
if (!o.send) {
  console.log("needs --send: it only ever talks to the local validators above");
  process.exit(0);
}

const program = address(o.program);
const validator = address(o.validator);
const [l1, er] = [rpcFor(o.l1), rpcFor(o.er)];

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
  console.log(`${pass ? "PASS" : "FAIL"}  ${name}${detail ? `  (${String(detail).slice(0, 220)})` : ""}`);
}

async function funded() {
  const signer = await generateKeyPairSigner();
  const signature = await l1.requestAirdrop(signer.address, lamports(5_000_000_000n)).send();
  await until(async () => (await l1.getSignatureStatuses([signature]).send()).value[0]?.confirmationStatus);
  return signer;
}

/** Challenge, sign, log in: the token a wallet reads the private rollup with. */
async function login(signer) {
  const challenge = await (await fetch(`${o.door}/auth/challenge?pubkey=${signer.address}`)).json();
  const signature = getBase58Decoder().decode(await signBytes(signer.keyPair.privateKey, getUtf8Encoder().encode(challenge.challenge)));
  const response = await fetch(`${o.door}/auth/login`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ pubkey: signer.address, challenge: challenge.challenge, signature }),
  });
  const body = await response.json().catch(() => ({}));
  if (!body.token) throw new Error(`login refused: ${response.status} ${JSON.stringify(body)} (challenge ${JSON.stringify(challenge)})`);
  return body.token;
}
/** What a read through the front door returns: `{ data }`, `{ missing }` or `{ refused }`. */
async function readThroughDoor(account, token) {
  const response = await fetch(token ? `${o.door}/?token=${token}` : o.door, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "getAccountInfo", params: [account, { encoding: "base64" }] }),
  });
  const text = await response.text();
  let body;
  try {
    body = JSON.parse(text);
  } catch {
    return { refused: `${response.status} ${text.slice(0, 120)}` };
  }
  if (body.error) return { refused: `${response.status} ${JSON.stringify(body.error)}` };
  return body.result?.value ? { data: Buffer.from(body.result.value.data[0], "base64") } : { missing: true };
}
/** Any JSON-RPC call through the front door; `{ result }` or `{ error }`. */
async function door(method, params, token) {
  const response = await fetch(token ? `${o.door}/?token=${token}` : o.door, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
  });
  const text = await response.text();
  try {
    return JSON.parse(text);
  } catch {
    return { error: `${response.status} ${text.slice(0, 120)}` };
  }
}
const show = (read) => (read.data ? `${read.data.length} bytes returned` : read.missing ? "answered as if the account did not exist" : `refused: ${read.refused}`);

const u64 = (data, offset) => new DataView(data.buffer, data.byteOffset, data.byteLength).getBigUint64(offset, true);
// Book: bids @16, best @24, best_bidder @32.
const readBook = async (rpc) => {
  const a = await accountBytes(rpc, book);
  return a && a.data.length >= 136 ? { owner: a.owner, bids: u64(a.data, 16), best: u64(a.data, 24), bidder: getBase58Decoder().decode(a.data.slice(32, 64)) } : null;
};

const payer = await funded();
const outsider = await funded();
const book = await pda(program, ["book"]);
const permission = await pda(PERMISSION_PROGRAM_ID, ["permission:", addressBytes(book)]);

await send(o, l1, "L1 Init (delegates the book)", [
  instruction(program, new Data(OP.INIT).key(validator), [ws(payer.address), w(book), r(SYSTEM_PROGRAM_ID), ...(await delegationTail(book, program))]),
], payer);
check("book is delegated on L1", (await accountBytes(l1, book))?.owner === DELEGATION_PROGRAM_ID);
const cloned = await until(async () => (await readBook(er))?.owner === program);
check("rollup sees the book as the program's", !cloned.timedOut);

const outsiderToken = await login(outsider);
const payerToken = await login(payer);
check("a wallet gets a token by signing a challenge", outsiderToken && payerToken);
const [doorOutsider, doorPayer] = [rpcFor(`${o.door}/?token=${outsiderToken}`), rpcFor(`${o.door}/?token=${payerToken}`)];

const before = await readThroughDoor(book, outsiderToken);
console.log(`      before Seal, an outsider's read through the door: ${show(before)}`);
console.log(`      before Seal, a read with no token: ${show(await readThroughDoor(book, null))}`);

await send(o, doorPayer, "ER Seal (through the door)", [
  instruction(program, new Data(OP.SEAL), [w(book), w(permission), w(MAGIC_VAULT_ID), r(MAGIC_PROGRAM_ID), r(PERMISSION_PROGRAM_ID)]),
], payer);
const permissionEr = await accountBytes(er, permission);
check("the permission exists in the rollup", permissionEr?.owner === PERMISSION_PROGRAM_ID, `${permissionEr?.data.length} bytes, owner ${permissionEr?.owner}`);
check("the permission does not exist on L1", (await accountBytes(l1, permission)) === null);

const asOutsider = await readThroughDoor(book, outsiderToken);
check("an outsider cannot read the sealed book", !asOutsider.data, show(asOutsider));
const asPayer = await readThroughDoor(book, payerToken);
check("the wallet that sealed it cannot read it either", !asPayer.data, show(asPayer));
const noToken = await readThroughDoor(book, null);
check("a read with no token gets nothing", !noToken.data, show(noToken));

const bid = await send(o, doorOutsider, "ER PlaceBid 700 by the outsider (through the door)", [
  instruction(program, new Data(OP.PLACE_BID).u64(700), [rs(outsider.address), w(book)]),
], outsider);
const after = await readBook(er);
check("the outsider's transaction changed the sealed book", after?.bids === 1n && after?.best === 700n && after?.bidder === outsider.address, `bids ${after?.bids}, best ${after?.best}`);
const afterDoor = await readThroughDoor(book, outsiderToken);
check("and the outsider still cannot read it", !afterDoor.data, show(afterDoor));

// The bid amount is in the transaction's data, so the transaction must be
// as unreadable to other wallets as the account is.
const transaction = (token) => door("getTransaction", [bid.signature, { encoding: "json", maxSupportedTransactionVersion: 0 }], token);
// What a returned transaction gives away: the bid is the 8 bytes after the opcode.
const bidData = getBase58Decoder().decode(new Data(OP.PLACE_BID).u64(700).done());
function exposure(answer) {
  const tx = answer.result;
  if (!tx) return { amount: false, text: answer.error ? `refused: ${JSON.stringify(answer.error)}` : "nothing returned" };
  const instructions = tx.transaction?.message?.instructions ?? [];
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
check("another wallet cannot list the book's transactions", !(history.result ?? []).length, history.result ? `${history.result.length} signatures` : JSON.stringify(history.error ?? null));
const bidderHistory = await door("getSignaturesForAddress", [outsider.address], payerToken);
console.log(`      another wallet listing the bidder's transactions: ${bidderHistory.result ? `${bidderHistory.result.length} signatures` : JSON.stringify(bidderHistory.error ?? null)}`);

await wait(3000);
check("nothing reached L1 (no commit was made)", (await readBook(l1))?.bids === 0n);

const failed = results.filter((x) => !x.pass);
console.log(`\n${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length ? 1 : 0);
