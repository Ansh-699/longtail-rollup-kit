// Shared plumbing for deploy, init and end-to-end scripts, lifted from
// Equinox's scripts/v2/lib.mjs. Every script is a dry run unless given
// --send: it prints what it would send and reads nothing but public state.
// Nothing here deploys or spends unless the user asks.
//
//   import { options, loadSigner, rpcFor, send, banner } from "rollup-kit-web/scripts";
//
// The token helpers use the package's own builders, so `dist/` must be
// built (`pnpm install` does it).
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import {
  appendTransactionMessageInstructions,
  createKeyPairSignerFromBytes,
  createSolanaRpc,
  createTransactionMessage,
  generateKeyPairSigner,
  getBase58Decoder,
  getUtf8Encoder,
  signBytes,
  getBase64EncodedWireTransaction,
  getSignatureFromTransaction,
  pipe,
  setTransactionMessageFeePayerSigner,
  setTransactionMessageLifetimeUsingBlockhash,
  signTransactionMessageWithSigners,
} from "@solana/kit";
import { ataPda, createAtaInstruction, createMintInstructions, customCode, MINT_SIZE, mintToInstruction } from "../dist/index.js";

export { customCode };

export const CLUSTERS = {
  devnet: "https://api.devnet.solana.com",
  localnet: "http://127.0.0.1:8899",
  "er-devnet": "https://devnet-as.magicblock.app",
  "er-local": "http://127.0.0.1:7799",
};

/**
 * `--name value` and `--flag` options with env fallbacks. `spec` adds the
 * script's own options: `{ amount: "5" }` reads `--amount`, default "5".
 * `argv` and `env` default to the process's.
 */
export function options(spec = {}, argv = process.argv.slice(2), env = process.env) {
  const get = (name) => {
    const i = argv.indexOf(`--${name}`);
    return i >= 0 && argv[i + 1] && !argv[i + 1].startsWith("--") ? argv[i + 1] : undefined;
  };
  const has = (name) => argv.includes(`--${name}`);
  const resolve = (v) => CLUSTERS[v] ?? v;
  const o = {
    send: has("send"),
    l1: resolve(get("l1") ?? env.L1_RPC_URL ?? "devnet"),
    er: resolve(get("er") ?? env.ER_RPC_URL ?? "er-devnet"),
    keypair: (get("keypair") ?? env.KEYPAIR ?? `${homedir()}/.config/solana/id.json`).replace(/^~/, homedir()),
    /** Unset means local mode: no delegation, no commits. */
    validator: get("validator") ?? env.VALIDATOR,
    get,
    has,
  };
  for (const [name, fallback] of Object.entries(spec)) o[name] = get(name) ?? fallback;
  return o;
}

/** The signer for a `solana-keygen` JSON file. Only called by a script the user runs. */
export async function loadSigner(path) {
  return createKeyPairSignerFromBytes(new Uint8Array(JSON.parse(readFileSync(path, "utf8"))));
}

export const rpcFor = (url) => createSolanaRpc(url);

/** Attaches signer objects to the accounts they sign for. */
export function attach(instruction, signers) {
  const byAddress = new Map(signers.map((s) => [s.address, s]));
  return {
    ...instruction,
    accounts: (instruction.accounts ?? []).map((a) => (a.role >= 2 && byAddress.has(a.address) ? { ...a, signer: byAddress.get(a.address) } : a)),
  };
}

// @solana/kit decodes integers in RPC answers as bigints; JSON has no
// bigint, so a safe one is printed as a number: `"Custom":28690`, not
// `"Custom":"28690"`.
const json = (v) => JSON.stringify(v, (_, x) => (typeof x === "bigint" ? (Number.isSafeInteger(Number(x)) ? Number(x) : x.toString()) : x));
const toHex = (bytes) => Array.from(bytes ?? [], (b) => b.toString(16).padStart(2, "0")).join("");

/**
 * Sends one transaction paid by `payer` (plus `extra` signers), or prints it
 * in a dry run. Returns `{ signature, ms, fee }` once confirmed: `ms` is
 * send to confirmed as seen by this client, `fee` the lamports the ledger
 * charged (null if the endpoint does not say). A dry run returns null.
 *
 * A failure throws an Error whose message holds the transaction error and
 * its logs, with `signature`, `err` (the transaction error), `code` (the
 * custom program error as a number, or null: `customCode`) and `logs`. A
 * private rollup's front door answers every caller with no logs: give the
 * rollup's own RPC as `logsFrom` and they are read there instead.
 */
export async function send(o, rpc, label, instructions, payer, extra = [], log = console.log, logsFrom = null) {
  if (!o.send) {
    log(`[dry-run] ${label}`);
    for (const ix of instructions) {
      log(`  program ${ix.programAddress}, ${(ix.accounts ?? []).length} accounts, data ${toHex(ix.data).slice(0, 80)}`);
    }
    return null;
  }
  const signers = [payer, ...extra];
  const { value: blockhash } = await rpc.getLatestBlockhash().send();
  const message = pipe(
    createTransactionMessage({ version: 0 }),
    (m) => setTransactionMessageFeePayerSigner(payer, m),
    (m) => setTransactionMessageLifetimeUsingBlockhash(blockhash, m),
    (m) => appendTransactionMessageInstructions(instructions.map((ix) => attach(ix, signers)), m),
  );
  const tx = await signTransactionMessageWithSigners(message);
  const signature = getSignatureFromTransaction(tx);
  const started = performance.now();
  // Retry only the same signed bytes while the RPC has no record of the
  // transaction. Re-signing with a fresh blockhash could pay out twice.
  const wire = getBase64EncodedWireTransaction(tx);
  const submit = () => rpc.sendTransaction(wire, { encoding: "base64", skipPreflight: true }).send();
  await submit();
  let nextRetry = started + 2_000;
  while (performance.now() - started < 30_000) {
    const { value } = await rpc.getSignatureStatuses([signature]).send();
    const status = value[0];
    if (status?.err) {
      let logs = (await fetchTx(rpc, signature))?.meta?.logMessages ?? [];
      if (!logs.length && logsFrom) logs = (await fetchTx(logsFrom, signature))?.meta?.logMessages ?? [];
      throw Object.assign(new Error(`${label} failed: ${json(status.err)}\n${logs.join("\n")}`), { signature, err: status.err, code: customCode(status.err), logs });
    }
    if (status?.confirmationStatus === "confirmed" || status?.confirmationStatus === "finalized") {
      const ms = Math.round(performance.now() - started);
      const fee = (await fetchTx(rpc, signature))?.meta?.fee ?? null;
      log(`${label}: ${signature} in ${ms} ms, fee ${fee ?? "unknown"}`);
      return { signature, ms, fee: fee === null ? null : Number(fee) };
    }
    if (!status && performance.now() >= nextRetry) {
      // A duplicate may be refused while the first send is being confirmed.
      await submit().catch(() => {});
      nextRetry = performance.now() + 2_000;
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw Object.assign(new Error(`${label}: not confirmed after 30 s (${signature})`), { signature, err: null, code: null, logs: [] });
}

/**
 * A transaction as `rpc` returns it, waiting up to 2 s for it to show.
 * Asks for version 1 transactions too: MagicBlock's committor sends them
 * on Solana, and an RPC asked for 0 refuses them ("Transaction version (1)
 * is not supported"). An RPC that will not take 1 is asked for 0.
 */
export async function fetchTx(rpc, signature) {
  const ask = (version) => rpc.getTransaction(signature, { encoding: "json", maxSupportedTransactionVersion: version, commitment: "confirmed" }).send();
  for (let i = 0; i < 20; i++) {
    let tx;
    try {
      tx = await ask(1).catch(() => ask(0));
    } catch {
      return null;
    }
    if (tx) return tx;
    await new Promise((r) => setTimeout(r, 100));
  }
  return null;
}

/** The rent-exempt minimum of an SPL mint on every cluster so far; a dry run uses it instead of asking. */
const MINT_RENT = 1_461_600n;

/**
 * Creates an SPL mint with `payer` as its mint authority (and no freeze
 * authority) and returns its address. `payer` pays and signs; the mint's
 * own key is made here and used once. In a dry run the address is real but
 * nothing exists at it.
 */
export async function createMint(o, rpc, payer, decimals, log = console.log) {
  const mint = await generateKeyPairSigner();
  const lamports = o.send ? await rpc.getMinimumBalanceForRentExemption(BigInt(MINT_SIZE)).send() : MINT_RENT;
  const instructions = createMintInstructions({ payer: payer.address, mint: mint.address, decimals, authority: payer.address, lamports });
  await send(o, rpc, `create mint ${mint.address} (${decimals} decimals)`, instructions, payer, [mint], log);
  return mint.address;
}

/** Creates `owner`'s associated token account for `mint` if it is not there, paid by `payer`, and returns its address. */
export async function createTokenAccount(o, rpc, payer, owner, mint, log = console.log) {
  await send(o, rpc, `token account of ${owner} for ${mint}`, [await createAtaInstruction(payer.address, owner, mint)], payer, [], log);
  return ataPda(owner, mint);
}

/**
 * Mints `amount` atoms of `mint` to `owner`, creating the associated token
 * account first if needed. `authority` is the mint authority; it pays and
 * signs. Returns the token account's address.
 */
export async function mintTo(o, rpc, authority, mint, owner, amount, log = console.log) {
  const instructions = [await createAtaInstruction(authority.address, owner, mint), await mintToInstruction(mint, owner, authority.address, amount)];
  await send(o, rpc, `mint ${amount} of ${mint} to ${owner}`, instructions, authority, [], log);
  return ataPda(owner, mint);
}

/**
 * Logs in to a private rollup's front door (MagicBlock's query filtering
 * service): asks a challenge, signs it with `signer`'s key, returns the
 * token. Read and send through `${door}/?token=${token}`.
 */
export async function login(door, signer) {
  const challenge = await (await fetch(`${door}/auth/challenge?pubkey=${signer.address}`)).json();
  const signature = getBase58Decoder().decode(await signBytes(signer.keyPair.privateKey, getUtf8Encoder().encode(challenge.challenge)));
  const response = await fetch(`${door}/auth/login`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ pubkey: signer.address, challenge: challenge.challenge, signature }),
  });
  const body = await response.json().catch(() => ({}));
  if (!response.ok || !body.token) throw new Error(`login refused: ${response.status}`);
  return body.token;
}

/** Rehearsals must refuse another cluster before sending any transaction. */
export async function devnetOnly(o, l1) {
  if (o.send && await l1.getGenesisHash().send() !== "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG") {
    throw new Error("This rehearsal only runs on Solana devnet");
  }
}

export async function accountBytes(rpc, account) {
  const { value } = await rpc.getAccountInfo(account, { encoding: "base64", commitment: "confirmed" }).send();
  return value ? { owner: value.owner, lamports: value.lamports, data: new Uint8Array(Buffer.from(value.data[0], "base64")) } : null;
}

export function loadJson(path) {
  return JSON.parse(readFileSync(path, "utf8"));
}

export function banner(o, what, log = console.log) {
  log(`${what}\n  L1 ${new URL(o.l1).origin}\n  ER ${new URL(o.er).origin}\n  mode ${o.validator ? `rollup (validator ${o.validator})` : "local (no delegation)"}\n  ${o.send ? "SENDING" : "dry run: pass --send to sign and send"}`);
}
