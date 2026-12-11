/** Build a transaction, have a wallet sign it, send it, and wait until the cluster confirms. */
import {
  address,
  appendTransactionMessageInstructions,
  compileTransaction,
  createTransactionMessage,
  getBase58Decoder,
  getTransactionEncoder,
  pipe,
  setTransactionMessageFeePayer,
  setTransactionMessageLifetimeUsingBlockhash,
  type Instruction,
  type Rpc,
  type SolanaRpcApi,
} from "@solana/kit";

export type SolanaChain = "solana:devnet" | "solana:mainnet";

/** Anything that can sign a serialized transaction: a wallet, an embedded wallet, a session key. */
export interface SigningWallet {
  /** `null` until the wallet is ready. */
  address: string | null;
  signTransaction(bytes: Uint8Array, chain?: SolanaChain): Promise<Uint8Array>;
}

export class TxFailure extends Error {
  readonly signature?: string;
  constructor(message: string, signature?: string) {
    super(message);
    this.name = "TxFailure";
    this.signature = signature;
  }
}

export interface Executed {
  signature: string;
  /** Send to confirmed, as seen by this client. */
  ms: number;
}

export interface ExecuteOptions {
  /** Passed to the wallet so it simulates against the right cluster. */
  chain?: SolanaChain;
  /** Turns a transaction error or its logs into a sentence; return `null` to fall back to the raw error. */
  explain?: (failure: unknown) => string | null;
  /** Poll interval. */
  pollMs?: number;
  /** Send the same bytes again after this many polls without a status. */
  resendEvery?: number;
  /** Give up after this long. */
  timeoutMs?: number;
}

type KitRpc = Rpc<SolanaRpcApi>;

const toBase64 = (bytes: Uint8Array) => btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
const json = (value: unknown) => JSON.stringify(value, (_, v) => (typeof v === "bigint" ? v.toString() : v));

/** The unsigned wire transaction (version 0) the wallet is asked to sign. */
export async function buildTransaction(rpc: KitRpc, feePayer: string, instructions: readonly Instruction[]): Promise<Uint8Array> {
  return (await build(rpc, feePayer, instructions)).bytes;
}

/** The unsigned transaction and the slot its blockhash was read at. */
async function build(rpc: KitRpc, feePayer: string, instructions: readonly Instruction[]) {
  const { context, value: blockhash } = await rpc.getLatestBlockhash().send();
  const message = pipe(
    createTransactionMessage({ version: 0 }),
    (m) => setTransactionMessageFeePayer(address(feePayer), m),
    (m) => setTransactionMessageLifetimeUsingBlockhash(blockhash, m),
    (m) => appendTransactionMessageInstructions(instructions, m),
  );
  return { bytes: new Uint8Array(getTransactionEncoder().encode(compileTransaction(message))), slot: context?.slot ?? 0n };
}

async function failureOf(rpc: KitRpc, signature: string, err: unknown, explain: ExecuteOptions["explain"]): Promise<string> {
  const fromErr = explain?.(err);
  if (fromErr) return fromErr;
  try {
    const tx = await rpc.getTransaction(signature as never, { encoding: "json", maxSupportedTransactionVersion: 0, commitment: "confirmed" }).send();
    const fromLogs = explain?.((tx?.meta?.logMessages ?? []).join("\n"));
    if (fromLogs) return fromLogs;
  } catch {
    // The transaction failed either way; fall through to the raw error.
  }
  return `The transaction failed: ${json(err)}`;
}

/**
 * Builds the transaction, has `wallet` sign it, sends it with preflight
 * skipped and polls until it is confirmed. While the cluster has not seen
 * it, the same signed bytes are sent again: RPC nodes sometimes accept a
 * transaction and never forward it, and resending the same bytes is safe.
 */
export async function execute(rpc: KitRpc, wallet: SigningWallet, instructions: readonly Instruction[], options: ExecuteOptions = {}): Promise<Executed> {
  if (!wallet.address) throw new TxFailure("The wallet is not ready to sign yet.");
  const unsigned = await buildTransaction(rpc, wallet.address, instructions);
  const signed = await wallet.signTransaction(unsigned, options.chain ?? "solana:devnet");
  return sendSigned(rpc, signed, options);
}

/**
 * The second half of `execute`, for a transaction that is already fully
 * signed (a relay that just added its signature, a script): sends it and
 * polls until it is confirmed, resending the same bytes meanwhile.
 */
export async function sendSigned(rpc: KitRpc, signed: Uint8Array, options: Omit<ExecuteOptions, "chain"> = {}): Promise<Executed> {
  const { pollMs = 100, resendEvery = 20, timeoutMs = 30_000 } = options;
  const started = performance.now();
  const wire = toBase64(signed) as never;
  const signature = await rpc.sendTransaction(wire, { encoding: "base64", skipPreflight: true }).send();
  const polls = Math.ceil(timeoutMs / pollMs);
  for (let i = 0; i < polls; i++) {
    if (i % resendEvery === resendEvery - 1) {
      void rpc
        .sendTransaction(wire, { encoding: "base64", skipPreflight: true })
        .send()
        .catch(() => undefined);
    }
    const { value } = await rpc.getSignatureStatuses([signature]).send();
    const status = value[0];
    if (status?.err) throw new TxFailure(await failureOf(rpc, signature, status.err, options.explain), signature);
    if (status?.confirmationStatus === "confirmed" || status?.confirmationStatus === "finalized") {
      return { signature, ms: Math.round(performance.now() - started) };
    }
    await new Promise((resolve) => setTimeout(resolve, pollMs));
  }
  throw new TxFailure(`The transaction was not confirmed within ${Math.round(timeoutMs / 1000)} seconds.`, signature);
}

/**
 * A wallet that signs and sends a transaction itself: Mobile Wallet
 * Adapter 2.0 makes sign-and-send the method every wallet must offer and
 * signing alone optional (`mobileWalletSender`).
 */
export interface SendingWallet {
  /** `null` until the wallet is ready. */
  address: string | null;
  /** Signs and sends `bytes`, no earlier than `minContextSlot`; resolves to the signature, base58 or its 64 bytes. */
  signAndSendTransaction(bytes: Uint8Array, options: { minContextSlot: bigint; chain: SolanaChain }): Promise<string | Uint8Array>;
}

/** JSON-RPC's "method not found": what a wallet without sign-and-send answers (Mobile Wallet Adapter 1.x allowed that). */
export const METHOD_NOT_FOUND = -32601;

/**
 * `execute` for a wallet that sends: builds the transaction, has `wallet`
 * sign and send it, and waits until the cluster confirms it. A wallet that
 * answers it has no such method (`METHOD_NOT_FOUND`) signs only, through
 * `signOnly` when given, and `execute` sends.
 */
export async function sendWithWallet(
  rpc: KitRpc,
  wallet: SendingWallet,
  instructions: readonly Instruction[],
  options: ExecuteOptions & { signOnly?: SigningWallet } = {},
): Promise<Executed> {
  if (!wallet.address) throw new TxFailure("The wallet is not ready to sign yet.");
  const { bytes, slot } = await build(rpc, wallet.address, instructions);
  const started = performance.now();
  let sent: string | Uint8Array;
  try {
    sent = await wallet.signAndSendTransaction(bytes, { minContextSlot: slot, chain: options.chain ?? "solana:devnet" });
  } catch (error) {
    if (!options.signOnly || (error as { code?: unknown } | null)?.code !== METHOD_NOT_FOUND) throw error;
    return execute(rpc, options.signOnly, instructions, options);
  }
  const signature = typeof sent === "string" ? sent : getBase58Decoder().decode(sent);
  return confirmSignature(rpc, signature, { ...options, started });
}

/**
 * Waits until the cluster confirms `signature`, a transaction this client
 * did not send itself (a wallet's sign-and-send, a relay), and explains a
 * failure as `execute` does. `started` (a `performance.now()` reading) is
 * when it was sent; `ms` counts from there.
 */
export async function confirmSignature(
  rpc: KitRpc,
  signature: string,
  options: Omit<ExecuteOptions, "chain" | "resendEvery"> & { started?: number } = {},
): Promise<Executed> {
  const { pollMs = 250, timeoutMs = 60_000, started = performance.now() } = options;
  for (let i = 0; i < Math.ceil(timeoutMs / pollMs); i++) {
    const { value } = await rpc.getSignatureStatuses([signature as never]).send();
    const status = value[0];
    if (status?.err) throw new TxFailure(await failureOf(rpc, signature, status.err, options.explain), signature);
    if (status?.confirmationStatus === "confirmed" || status?.confirmationStatus === "finalized") {
      return { signature, ms: Math.round(performance.now() - started) };
    }
    await new Promise((resolve) => setTimeout(resolve, pollMs));
  }
  throw new TxFailure(`The transaction was sent, but it was not confirmed within ${Math.round(timeoutMs / 1000)} seconds.`, signature);
}
